//! Command-line overrides, file settings, and final view resolution.
use crate::{
    inferrig,
    settings::{self, Profile, Theme, View},
    ColorMode,
};
use std::time::Duration;
use trofeo_lcd::{hotkey, Rotation};

/// Seberapa besar background diredupkan saat dimuat (persen). Diproses SEKALI
/// di awal, jadi nol biaya per frame. 0 = tidak diredupkan.
///
/// Nilainya sengaja rendah supaya gambar tetap seenak mungkin dilihat;
/// keterbacaan yang mana pun belum tetap dijamin auto-kontras per baris
/// (`background::Background::text_color_for`), bukan oleh redupkan ini.
const DEFAULT_BACKGROUND_DIM: u8 = 15;
/// Nilai default argumen CLI (lihat `Config` & `parse_args`) — semua bisa
/// dioverride lewat `--idle-fps`, `--active-fps`, dll.
const DEFAULT_IDLE_FPS: f32 = 2.0;
const DEFAULT_ACTIVE_FPS: f32 = 15.0;
/// Ambang batas puncak amplitude time-domain (0.0-1.0) untuk dianggap "diam".
/// Nilai audio digital murni (bukan noise mikrofon) biasanya benar-benar 0
/// saat diam, jadi ambang kecil ini terutama jaga-jaga dari noise/DC-offset
/// sangat kecil dari path capture WASAPI.
pub(super) const DEFAULT_SILENCE_THRESHOLD: f32 = 0.005;
/// Berapa lama harus diam TERUS-MENERUS sebelum turun ke `idle-fps` — supaya
/// tidak "kedip-kedip" antar FPS pas ada jeda pendek di antara lagu/suara.
/// Naik ke `active-fps` sebaliknya SELALU langsung (tanpa delay) begitu ada
/// suara, supaya visualizer tetap responsif.
const DEFAULT_SILENCE_TIMEOUT_MS: u64 = 800;
fn parse_rotation(deg: u32) -> anyhow::Result<Rotation> {
    match deg {
        0 => Ok(Rotation::Deg0),
        90 => Ok(Rotation::Deg90),
        180 => Ok(Rotation::Deg180),
        270 => Ok(Rotation::Deg270),
        other => anyhow::bail!("--rotate: {other} tidak valid (pakai 0, 90, 180, atau 270)"),
    }
}

/// Default interval polling warna OpenRGB (lihat `--openrgb-poll-ms`).
const DEFAULT_OPENRGB_POLL_MS: u64 = 300;

/// Default interval pengiriman data ke display DeepCool (lihat
/// `--deepcool-update-ms`).
const DEFAULT_DEEPCOOL_UPDATE_MS: u64 = 1000;

/// Konfigurasi dari argumen command-line (lihat `parse_args`).
pub(super) struct Config {
    pub(super) idle_fps: f32,
    pub(super) active_fps: f32,
    pub(super) silence_threshold: f32,
    pub(super) silence_timeout: Duration,
    pub(super) color_mode: ColorMode,
    /// Kalau `Some`, warna bar EQ mengikuti (polling) warna device OpenRGB
    /// yang namanya mengandung string ini — lihat `src/openrgb_sync.rs`.
    /// `color_mode` di atas dipakai sebagai fallback selama belum ada
    /// pembacaan pertama yang berhasil (OpenRGB belum jalan/device belum
    /// ketemu).
    pub(super) openrgb_device: Option<String>,
    pub(super) openrgb_poll_ms: u64,
    /// Path gambar background (PNG/BMP). Kalau `None`, layar digambar polos
    /// seperti biasa. Lihat `src/background.rs`.
    pub(super) background: Option<std::path::PathBuf>,
    /// Berapa persen background diredupkan saat dimuat.
    pub(super) background_dim: u8,
    /// Kalau `true`, jendela konsol disembunyikan (`FreeConsole`) begitu
    /// argumen selesai diparse — dipakai untuk jalan dari Task Scheduler/
    /// shortcut tanpa menampilkan jendela. Tidak menulis log ke file manapun.
    /// Hanya berlaku di Windows — di OS lain diabaikan (dengan peringatan).
    pub(super) hide_console: bool,
    /// Integrasi DeepCool Digital (kirim data CPU ke display cooler/casing
    /// DeepCool via HID) — aktif secara default, bisa dimatikan dengan
    /// `--no-deepcool`.
    pub(super) deepcool_enabled: bool,
    /// Interval pengiriman data ke display DeepCool, ms (dibatasi 100-2000).
    pub(super) deepcool_update_ms: u64,
    /// Global hotkey tangkapan layar LCD sebagai PNG ke Desktop
    /// — (virtual-key code, label asli dari argumen). `None` = NONAKTIF
    /// (default); aktif hanya kalau `--screenshot-key` diberikan.
    pub(super) screenshot_key: Option<(u32, String)>,
    /// Rotasi layar (0/90/180/270 derajat).
    pub(super) rotation: Rotation,
    /// Tampilan lama (bar EQ / jam idle / dashboard). Default: grid layout baru.
    pub(super) view: View,
    pub(super) theme: Theme,
    pub(super) net_peak_half_life_secs: f64,
    /// Matikan semua jalur audio/media: tanpa capture loopback, tanpa
    /// watcher judul lagu, tanpa pembacaan volume master. Dipakai kalau
    /// layar hanya untuk monitoring sistem (bukan visualizer musik).
    pub(super) no_audio: bool,
    /// Override manual rotasi wire untuk panel HID 0416:5302 (derajat
    /// 0/90/180/270). `None` = pakai hasil tabel dari byte PM/SUB handshake.
    pub(super) hid_rotate: Option<u32>,
}

fn print_help() {
    println!(
        "Pemakaian: trofeo_lcd [OPSI]\n\
         \n\
         FPS pengiriman ke layar adaptif: turun ke --idle-fps saat tidak ada\n\
         suara terdeteksi, naik ke --active-fps begitu ada suara lagi.\n\
         \n\
         --config <PATH>           Dashboard JSON configuration\n\
         --profile <NAME>          grid (default), inference, classic\n\
         --theme <NAME>            standard or monitor\n\
         --audio / --no-audio      Atur capture audio, volume dan judul lagu\n\
         Opsi:\n\
         \x20\x20--idle-fps <N>            FPS saat diam (default: {DEFAULT_IDLE_FPS})\n\
         \x20\x20--active-fps <N>          FPS saat ada suara (default: {DEFAULT_ACTIVE_FPS})\n\
         \x20\x20--silence-threshold <N>   Ambang puncak amplitude (0.0-1.0) untuk\n\
         \x20\x20                          dianggap diam (default: {DEFAULT_SILENCE_THRESHOLD})\n\
         \x20\x20--silence-timeout-ms <N>  Lama diam berturut-turut sebelum turun ke\n\
         \x20\x20                          idle-fps, dalam milidetik (default: {DEFAULT_SILENCE_TIMEOUT_MS})\n\
         \x20\x20--color <MODE>            Warna bar EQ: 'default' (gradien hijau->\n\
         \x20\x20                          kuning->merah, ini nilai bawaan), atau warna\n\
         \x20\x20                          custom satu warna tetap dalam format\n\
         \x20\x20                          '#RRGGBB' atau 'R,G,B' (mis. '--color red',\n\
         \x20\x20                          '--color #ff0000', atau '--color 255,0,0')\n\
         \x20\x20--openrgb-device <NAMA>   Sinkronkan warna bar EQ dengan warna device\n\
         \x20\x20                          OpenRGB yang namanya mengandung <NAMA> (cocok\n\
         \x20\x20                          sebagian, tanpa peduli huruf besar/kecil; lihat\n\
         \x20\x20                          nama persis di panel kiri aplikasi OpenRGB).\n\
         \x20\x20                          Butuh OpenRGB berjalan + SDK Server aktif\n\
         \x20\x20                          (Settings > SDK Server > Enable). Selama belum\n\
         \x20\x20                          terhubung/device belum ketemu, dipakai --color\n\
         \x20\x20                          (atau default) sebagai fallback. Ini POLLING\n\
         \x20\x20                          (baca snapshot warna secara berkala), bukan\n\
         \x20\x20                          mendaftarkan trofeo-lcd sebagai device OpenRGB —\n\
         \x20\x20                          efek animasi di device sumber tidak ikut mulus.\n\
         \x20\x20--openrgb-poll-ms <N>     Interval polling OpenRGB dalam ms\n\
         \x20\x20                          (default: {DEFAULT_OPENRGB_POLL_MS})\n\
         \x20\x20--no-deepcool              Matikan integrasi DeepCool (kirim data CPU ke\n\
         \x20\x20                          display cooler/casing DeepCool lewat HID).\n\
         \x20\x20                          Default: AKTIF.\n\
         \x20\x20--deepcool-update-ms <N>   Interval kirim data ke display DeepCool, ms\n\
         \x20\x20                          (100-2000; default: {DEFAULT_DEEPCOOL_UPDATE_MS})\n\
         \x20\x20--hide-console            Sembunyikan jendela konsol begitu program\n\
         \x20\x20                          mulai jalan. Cocok dipakai lewat shortcut/\n\
         \x20\x20                          Task Scheduler saat login. Tidak menulis log\n\
         \x20\x20                          ke file. Hanya berlaku di Windows.\n\
         \x20\x20-k, --screenshot-key <KEY>  Hotkey global Windows untuk menyimpan gambar\n\
         \x20\x20                          frame LCD sebagai PNG ke Desktop\n\
         \x20\x20                          (f1-f12 atau printscreen). Default: NONAKTIF.\n\
         \x20\x20--background <PATH>      Gambar latar (PNG/BMP/JPEG). Disesuaikan\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20dengan ukuran layar (potong, bukan gepeng).\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20Gambar yang terlalu detail ditolak:\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20JPEG-nya tidak muat dalam batas firmware.\n\
         \x20\x20--background-dim <0-100>  Redupkan background saat dimuat agar teks\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20lebih terbaca (default: 15, nol biaya per frame).\n\
         \x20\x20--rotate <DERAJAT>        Rotasi layar: 0, 90, 180, atau 270\n\
         \x20\x20                          (default: 0 / tidak diputar).\n\
         \x20\x20--classic                 Pakai tampilan lama (bar EQ / jam idle /\n\
         \x20\x20                          dashboard). Default: grid layout baru.\n\
         \x20\x20--no-audio                Matikan capture audio, volume dan judul (tanpa\n\
         \x20\x20                          WASAPI/PulseAudio, tanpa now-playing).\n\
         \x20\x20--inferrig-url <URL>      Base URL InferRig (profil inference)\n\
         \x20\x20                          (default: http://127.0.0.1:5577).\n\
         \x20\x20--no-inferrig             Matikan panel AI INFERENCE (InferRig).\n\
         \x20\x20--hid-rotate <DERAJAT>    Override rotasi wire panel HID 0416:5302\n\
         \x20\x20                          (0/90/180/270; default: dari handshake).\n\
         \x20\x20-h, --help                Tampilkan bantuan ini"
    );
}

/// Nama warna umum yang bisa dipakai langsung tanpa perlu tahu kode hex/RGB.
fn named_color(name: &str) -> Option<(u8, u8, u8)> {
    Some(match name.to_ascii_lowercase().as_str() {
        "red" | "merah" => (0xFF, 0x00, 0x00),
        "green" | "hijau" => (0x00, 0xFF, 0x00),
        "blue" | "biru" => (0x00, 0x00, 0xFF),
        "yellow" | "kuning" => (0xFF, 0xFF, 0x00),
        "cyan" => (0x00, 0xFF, 0xFF),
        "magenta" | "pink" => (0xFF, 0x00, 0xFF),
        "white" | "putih" => (0xFF, 0xFF, 0xFF),
        "orange" | "oranye" => (0xFF, 0xA5, 0x00),
        "purple" | "ungu" => (0x80, 0x00, 0x80),
        _ => return None,
    })
}

/// Parse argumen `--color`: `"default"`, nama warna umum (`"red"`, `"merah"`,
/// dst.), `"#RRGGBB"`, atau `"R,G,B"`.
fn parse_color(raw: &str) -> anyhow::Result<ColorMode> {
    let raw = raw.trim();

    if raw.eq_ignore_ascii_case("default") {
        return Ok(ColorMode::Default);
    }

    if let Some((r, g, b)) = named_color(raw) {
        return Ok(ColorMode::Custom(r, g, b));
    }

    if let Some(hex) = raw.strip_prefix('#') {
        if hex.len() == 6 && hex.is_ascii() {
            let parse_byte = |s: &str| {
                u8::from_str_radix(s, 16)
                    .map_err(|_| anyhow::anyhow!("--color: '{raw}' bukan hex RGB yang valid"))
            };
            let r = parse_byte(&hex[0..2])?;
            let g = parse_byte(&hex[2..4])?;
            let b = parse_byte(&hex[4..6])?;
            return Ok(ColorMode::Custom(r, g, b));
        }
        anyhow::bail!("--color: '{raw}' harus berformat '#RRGGBB' (6 digit hex)");
    }

    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() == 3 {
        let parse_component = |s: &str| {
            s.parse::<u8>().map_err(|_| {
                anyhow::anyhow!(
                    "--color: '{raw}' bukan format 'R,G,B' yang valid (tiap komponen 0-255)"
                )
            })
        };
        let r = parse_component(parts[0])?;
        let g = parse_component(parts[1])?;
        let b = parse_component(parts[2])?;
        return Ok(ColorMode::Custom(r, g, b));
    }

    anyhow::bail!(
        "--color: '{raw}' tidak dikenali (pakai 'default', nama warna seperti 'red', \
         '#RRGGBB', atau 'R,G,B')"
    );
}

/// Parse argumen command-line, isi nilai default kalau tidak diberikan.
pub(super) fn parse_args() -> anyhow::Result<Config> {
    parse_args_from(std::env::args().skip(1))
}

pub(super) fn parse_args_from(mut args: impl Iterator<Item = String>) -> anyhow::Result<Config> {
    let mut config_path = None;
    let mut theme = None;
    let mut idle_fps = None;
    let mut active_fps = None;
    let mut silence_threshold = DEFAULT_SILENCE_THRESHOLD;
    let mut silence_timeout_ms = DEFAULT_SILENCE_TIMEOUT_MS;
    let mut color_mode = ColorMode::Default;
    let mut openrgb_device: Option<String> = None;
    let mut background_path: Option<String> = None;
    let mut background_dim: u8 = DEFAULT_BACKGROUND_DIM;
    let mut openrgb_poll_ms = DEFAULT_OPENRGB_POLL_MS;
    let mut hide_console = false;
    let mut deepcool_enabled = true;
    let mut deepcool_update_ms = DEFAULT_DEEPCOOL_UPDATE_MS;
    let mut screenshot_key: Option<(u32, String)> = None;
    let mut rotation = Rotation::Deg0;
    let mut profile = None;
    let mut audio = None;
    let mut inferrig_url = None;
    let mut inferrig_enabled = true;
    let mut hid_rotate: Option<u32> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--idle-fps" => idle_fps = Some(next_f32(&mut args, "--idle-fps")?),
            "--active-fps" => active_fps = Some(next_f32(&mut args, "--active-fps")?),
            "--silence-threshold" => {
                silence_threshold = next_f32(&mut args, "--silence-threshold")?
            }
            "--silence-timeout-ms" => {
                silence_timeout_ms = next_u64(&mut args, "--silence-timeout-ms")?
            }
            "--color" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--color butuh satu nilai setelahnya"))?;
                color_mode = parse_color(&raw)?;
            }
            "--openrgb-device" => {
                let raw = args.next().ok_or_else(|| {
                    anyhow::anyhow!("--openrgb-device butuh satu nilai setelahnya")
                })?;
                if raw.trim().is_empty() {
                    anyhow::bail!("--openrgb-device tidak boleh kosong");
                }
                openrgb_device = Some(raw);
            }
            "--openrgb-poll-ms" => {
                openrgb_poll_ms = next_u64(&mut args, "--openrgb-poll-ms")?;
            }
            "--no-deepcool" => deepcool_enabled = false,
            "--deepcool-update-ms" => {
                deepcool_update_ms = next_u64(&mut args, "--deepcool-update-ms")?;
            }
            "--hide-console" => hide_console = true,
            "-k" | "--screenshot-key" => {
                let raw = args.next().ok_or_else(|| {
                    anyhow::anyhow!("--screenshot-key butuh nama tombol (f1-f12, printscreen)")
                })?;
                screenshot_key = Some((
                    hotkey::parse_key_name(&raw)?,
                    raw.trim().to_ascii_lowercase(),
                ));
            }
            "--background-dim" => {
                let raw = args.next().ok_or_else(|| {
                    anyhow::anyhow!("--background-dim butuh nilai 0-100 setelahnya")
                })?;
                let v: u32 = raw
                    .trim()
                    .parse()
                    .map_err(|_| anyhow::anyhow!("--background-dim: '{raw}' bukan angka"))?;
                if v > 100 {
                    anyhow::bail!("--background-dim harus 0-100");
                }
                background_dim = v as u8;
            }
            "--background" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--background butuh path gambar setelahnya"))?;
                if raw.trim().is_empty() {
                    anyhow::bail!("--background tidak boleh kosong");
                }
                background_path = Some(raw);
            }
            "--rotate" => {
                let raw = args.next().ok_or_else(|| {
                    anyhow::anyhow!(
                        "--rotate butuh satu nilai derajat setelahnya (0, 90, 180, 270)"
                    )
                })?;
                let deg: u32 = raw
                    .parse()
                    .map_err(|_| anyhow::anyhow!("--rotate: '{raw}' bukan angka yang valid"))?;
                rotation = parse_rotation(deg)?;
            }
            "--config" => {
                config_path =
                    Some(std::path::PathBuf::from(args.next().ok_or_else(|| {
                        anyhow::anyhow!("--config requires a path")
                    })?))
            }
            "--profile" => {
                profile = Some(match args.next().as_deref() {
                    Some("grid") => Profile::Grid,
                    Some("classic") => Profile::Classic,
                    Some("inference") => Profile::Inference,
                    _ => anyhow::bail!("--profile requires grid, inference or classic"),
                })
            }
            "--theme" => {
                theme = Some(match args.next().as_deref() {
                    Some("standard") => Theme::Standard,
                    Some("monitor") => Theme::Monitor,
                    _ => anyhow::bail!("--theme requires standard or monitor"),
                })
            }
            "--classic" => profile = Some(Profile::Classic),
            "--audio" => audio = Some(true),
            "--no-audio" => audio = Some(false),
            "--no-inferrig" => inferrig_enabled = false,
            "--inferrig-url" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--inferrig-url butuh satu nilai setelahnya"))?;
                if raw.trim().is_empty() {
                    anyhow::bail!("--inferrig-url tidak boleh kosong");
                }
                inferrig_url = Some(raw);
            }
            "--hid-rotate" => {
                let raw = args.next().ok_or_else(|| {
                    anyhow::anyhow!(
                        "--hid-rotate butuh satu nilai derajat setelahnya (0, 90, 180, 270)"
                    )
                })?;
                let deg: u32 = raw
                    .parse()
                    .map_err(|_| anyhow::anyhow!("--hid-rotate: '{raw}' bukan angka yang valid"))?;
                if !matches!(deg, 0 | 90 | 180 | 270) {
                    anyhow::bail!("--hid-rotate harus 0, 90, 180, atau 270");
                }
                hid_rotate = Some(deg);
            }
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other => {
                anyhow::bail!("argumen tidak dikenal: '{other}' (pakai --help untuk daftar opsi)");
            }
        }
    }

    let file = settings::load(config_path.as_deref())?;
    let theme = theme.or(file.theme);
    let profile = profile
        .or(file.profile)
        .unwrap_or(if theme == Some(Theme::Monitor) {
            Profile::Inference
        } else {
            Profile::default()
        });
    let inference = profile == Profile::Inference;
    let theme = theme.unwrap_or(if inference {
        Theme::Monitor
    } else {
        Theme::Standard
    });
    let no_audio = !audio.or(file.audio).unwrap_or(!inference);
    let idle_fps =
        idle_fps
            .or(file.idle_fps)
            .unwrap_or(if inference { 3.0 } else { DEFAULT_IDLE_FPS });
    let active_fps = active_fps.or(file.active_fps).unwrap_or(DEFAULT_ACTIVE_FPS);
    let inferrig_url = if inference && inferrig_enabled {
        Some(inferrig::base_url(
            inferrig_url
                .or(file.inferrig_url)
                .as_deref()
                .unwrap_or("http://127.0.0.1:5577"),
        )?)
    } else {
        None
    };
    let net_peak_half_life_secs =
        file.net_peak_half_life_secs
            .unwrap_or(if inference { 2.0 } else { 0.0 });
    if !net_peak_half_life_secs.is_finite() || net_peak_half_life_secs < 0.0 {
        anyhow::bail!("net_peak_half_life_secs must be finite and nonnegative");
    }
    trofeo_lcd::frame_interval(idle_fps)?;
    trofeo_lcd::frame_interval(active_fps)?;
    if !(0.0..=1.0).contains(&silence_threshold) {
        anyhow::bail!("--silence-threshold must be in 0..=1");
    }
    if openrgb_poll_ms == 0 {
        anyhow::bail!("--openrgb-poll-ms harus > 0");
    }
    if deepcool_update_ms == 0 {
        anyhow::bail!("--deepcool-update-ms harus > 0");
    }

    Ok(Config {
        idle_fps,
        active_fps,
        silence_threshold,
        silence_timeout: Duration::from_millis(silence_timeout_ms),
        color_mode,
        openrgb_device,
        openrgb_poll_ms,
        background: background_path.map(std::path::PathBuf::from),
        background_dim,
        hide_console,
        deepcool_enabled,
        deepcool_update_ms,
        screenshot_key,
        rotation,
        view: View::resolve(profile, theme, inferrig_url),
        theme,
        net_peak_half_life_secs,
        no_audio,
        hid_rotate,
    })
}

fn next_f32(args: &mut impl Iterator<Item = String>, flag: &str) -> anyhow::Result<f32> {
    let raw = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("{flag} butuh satu nilai angka setelahnya"))?;
    raw.parse::<f32>()
        .map_err(|_| anyhow::anyhow!("{flag}: '{raw}' bukan angka yang valid"))
}

fn next_u64(args: &mut impl Iterator<Item = String>, flag: &str) -> anyhow::Result<u64> {
    let raw = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("{flag} butuh satu nilai angka setelahnya"))?;
    raw.parse::<u64>()
        .map_err(|_| anyhow::anyhow!("{flag}: '{raw}' bukan angka bulat yang valid"))
}
