//! Baca suhu paket CPU dan power draw (Watt) langsung dari hardware.
//!
//! - **Windows**: driver PawnIO + baca MSR/SMN langsung (AMD Zen 1–4 lewat
//!   modul resmi `AMDFamily17.bin`, di-embed saat compile). Lihat `mod imp`
//!   di bawah untuk detail register.
//! - **Linux**: sysfs standar kernel.
//!   - **Suhu**: modul kernel bawaan `k10temp` (built-in, semua CPU Zen).
//!   - **Power — Zen 4+ (Ryzen 7000/8000/9000, termasuk 7500F)**: RAPL
//!     powercap `/sys/class/powercap/intel-rapl:N/energy_uj` (zona
//!     "package"). Nama drivernya `intel_rapl_msr` (config `CONFIG_INTEL_RAPL`,
//!     otomatis aktif di semua distro modern) — awalnya untuk Intel, tapi
//!     sejak dukungan AMD masuk (patches dari Google/AMD) driver ini membaca
//!     MSR RAPL AMD (`MSR_PKG_ENERGY_STAT`/`0xC001_029B`, register yang sama
//!     dengan jalur Windows) sehingga angkanya setara. Ini PEMBACAAN UTAMA
//!     untuk Zen 4+, karena `amd_energy` sudah dihapus dari mainline dan
//!     `zenpower`/`zenpower3` TIDAK mendukung Zen 4 (SVI3, bukan SVI2).
//!   - **Power — Zen 1-3**: `zenpower`/`zenpower3` (driver komunitas
//!     out-of-tree, AUR: `zenpower3-dkms`), baca power dari telemetri SVI2
//!     VRM. Lihat komentar di `mod imp` (Linux) untuk detail kenapa dan
//!     bagaimana sumber-sumber ini dibedakan (`PowerSource`).
//! - Platform lain (macOS, dst.): semua sensor `None`, program tetap jalan.
//!
//! # Cakupan CPU
//! Hanya **AMD Ryzen (Zen 1 s/d Zen 4)** — di KEDUA platform. CPU Intel
//! tidak di-cover: `CpuSensor::new()` tetap berhasil, tapi semua sensor
//! `None` (baris info menampilkan N/A, program tidak crash).
//!
//! # Catatan akurasi suhu (Windows)
//! Formula decode suhu (layout bit + kondisi offset 49°C) di-port dari
//! `Amd17Cpu.cs` milik LibreHardwareMonitor. Bandingkan bacaan pertama
//! dengan Ryzen Master/HWiNFO untuk konfirmasi di CPU spesifik kamu.

// ---------------------------------------------------------------------------
// Windows: PawnIO + MSR/SMN langsung
// ---------------------------------------------------------------------------
#[cfg(windows)]
mod imp {
    use crate::pawnio::PawnIo;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

    /// Modul PawnIO resmi untuk AMD Family 17h–1Ah, di-embed saat compile.
    /// Diunduh dari release `AMDFamily17.bin` di repo PawnIO.Modules.
    pub(super) static AMD_MODULE: &[u8] = include_bytes!("resources/AMDFamily17.bin");

    // --- Alamat register ---

    /// MSR AMD: energy unit (Joule per LSB counter energi).
    pub(super) const MSR_PWR_UNIT: u64 = 0xC001_0299;
    /// MSR AMD: counter energi paket CPU kumulatif (32-bit efektif, wrap-around).
    pub(super) const MSR_PKG_ENERGY_STAT: u64 = 0xC001_029B;
    /// Offset register SMN `THM_TCON_CUR_TMP` — suhu paket CPU.
    pub(super) const SMN_THM_TCON_CUR_TMP: u64 = 0x0005_9800;

    /// Named mutex yang harus dipegang sebelum akses SMN (indirect PCI config
    /// space), sesuai dokumentasi modul AMD PawnIO — mencegah race dengan tool
    /// lain (HWiNFO, Ryzen Master, dst.) yang juga akses jalur yang sama.
    const PCI_MUTEX: &str = "Global\\Access_PCI";

    /// RAII guard untuk named Win32 mutex: acquire saat dibuat, release+close
    /// otomatis saat di-drop. Dipakai untuk serialisasi akses SMN.
    pub(super) struct MutexGuard(HANDLE);

    impl MutexGuard {
        pub(super) fn acquire(name: &str) -> Option<Self> {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: wide adalah null-terminated UTF-16 valid; null attr = default.
            let handle = unsafe {
                CreateMutexW(
                    None,  // default security attributes
                    false, // bukan owner awal
                    PCWSTR(wide.as_ptr()),
                )
            }
            .ok()?;

            // WAIT_FAILED = 0xFFFF_FFFF — semua nilai lain (termasuk
            // WAIT_ABANDONED = 0x80) berarti kita sekarang memegang mutex.
            let wait_result = unsafe { WaitForSingleObject(handle, 40) };
            if !matches!(wait_result.0, 0 | 0x80) {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return None;
            }
            Some(MutexGuard(handle))
        }

        pub(super) fn acquire_pci() -> Option<Self> {
            Self::acquire(PCI_MUTEX)
        }
    }

    impl Drop for MutexGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// Decode energy unit dari `MSR_PWR_UNIT`: bit `[12:8]` adalah `ESU`,
    /// dan unit = 0.5^ESU Joule per LSB (sesuai dokumentasi AMD RAPL).
    pub(super) fn read_energy_unit(pawnio: &PawnIo) -> Option<f64> {
        let raw = pawnio
            .execute("ioctl_read_msr", &[MSR_PWR_UNIT], 1)?
            .first()
            .copied()?;
        let esu = (raw >> 8) & 0x1F;
        Some(0.5_f64.powi(esu as i32))
    }
}

// ---------------------------------------------------------------------------
// Linux: sysfs — tidak butuh root, cukup baca file teks biasa di /sys.
//
// Suhu: k10temp (built-in kernel, semua CPU Zen didukung).
//
// Power — tiga sumber, yang klasifikasi & cara hitungnya dijelaskan lengkap
// di enum `PowerSource` di bawah:
//
// 1. RAPL powercap (/sys/class/powercap/intel-rapl:N/energy_uj, zona
//    "package") — jalur UTAMA untuk Zen 4+ (Ryzen 7000/8000/9000, termasuk
//    7500F). Driver kernel MAINLINE `intel_rapl_msr` (dari config
//    CONFIG_INTEL_RAPL) awalnya untuk Intel, tapi sejak dukungan AMD masuk
//    (patches dari Google sejak ~Linux 5.8, lalu diperluas), driver ini
//    membaca MSR RAPL AMD — `MSR_PKG_ENERGY_STAT`, register 0xC001_029B
//    yang SAMA persis dengan jalur Windows proyek ini. Artinya di Zen 4+
//    (yang pakai SVI3, bukan SVI2) power KEMBALI bisa terbaca di Linux lewat
//    jalur RAPL, setara angka Windows.
//
// 2. amd_energy (hwmon RAPL) — SEBENARNYA modul ini DIHAPUS TOTAL dari
//    kernel Linux mainstream sejak versi 5.13 (April 2021) karena sengketa
//    AMD vs maintainer hwmon soal mitigasi celah keamanan Platypus. Kode di
//    bawah tetap MENCOBA-nya dulu (untuk jaga-jaga kalau ada distro/kernel
//    custom yang masih membawanya), lalu fallback ke sumber lain.
//
// 3. zenpower/zenpower3 (hwmon SVI2) — driver komunitas out-of-tree (AUR:
//    `zenpower3-dkms`). Hanya mendukung Zen 1-3; di Zen 4+ yang sudah pindah
//    ke telemetri SVI3, driver ini TIDAK bekerja (bukan soal konfigurasi,
//    memang tidak didukung). Format datanya beda: sudah berupa WATT SESAAT
//    (`powerN_input`), bukan counter energi kumulatif — jadi tidak perlu
//    dihitung selisih dari waktu ke waktu.
// ---------------------------------------------------------------------------
#[cfg(target_os = "linux")]
mod imp {
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Cari folder `/sys/class/hwmon/hwmonN` yang isi file `name`-nya persis
    /// cocok dengan nama driver (mis. "k10temp", "amd_energy", "zenpower").
    pub(super) fn find_hwmon_dir(driver_name: &str) -> Option<PathBuf> {
        let entries = fs::read_dir("/sys/class/hwmon").ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(name) = fs::read_to_string(path.join("name")) {
                if name.trim() == driver_name {
                    return Some(path);
                }
            }
        }
        None
    }

    /// Sumber pembacaan power CPU — bentuk data tiap sumber beda semantiknya:
    #[derive(Clone)]
    pub(super) enum PowerSource {
        /// **RAPL powercap** — jalur UTAMA di Zen 4+ (Ryzen 7000/8000/9000,
        /// termasuk Ryzen 7500F). Driver kernel mainline `intel_rapl_msr`
        /// (dibuat pertama untuk Intel, tapi sejak Linux ~5.8+. sudah
        /// membaca RAPL AMD juga lewat patches dari Google/AMD) mengekspos
        /// counter energi paket sebagai `/sys/class/powercap/intel-rapl:N/
        /// energy_uj` (zona "package-N", satuan microjoule kumulatif) —
        /// HARUS dihitung selisih dari waktu ke waktu untuk dapat Watt.
        /// Angkanya setara jalur MSR Windows (`MSR_PKG_ENERGY_STAT`), karena
        /// memang membaca register yang sama.
        Rapl(PathBuf),
        /// amd_energy (RAPL hwmon, kalau kebetulan ada di kernel custom) —
        /// `energyN_input` kumulatif dalam microjoule, HARUS dihitung selisih
        /// dari waktu ke waktu untuk dapat satuan Watt (lihat `calc_power_watts`).
        Energy(PathBuf),
        /// zenpower — satu atau lebih `powerN_input` yang SUDAH dalam
        /// microwatt SESAAT (bukan kumulatif), tinggal dibaca & dijumlahkan
        /// langsung. zenpower biasa expose lebih dari satu rail (mis. "SVI2
        /// Core" + "SVI2 SoC" terpisah) — dijumlahkan semua supaya dapat
        /// estimasi total yang paling dekat dengan power draw paket CPU
        /// (pendekatan lewat VRM telemetry, bukan RAPL — jangan berharap
        /// akurasi identik dengan Windows/amd_energy, tapi cukup untuk
        /// ditampilkan sebagai indikator).
        Instant(Vec<PathBuf>),
    }

    /// Di dalam hwmon `amd_energy`, cari file `energyN_input` yang label-nya
    /// mengandung "ocket" (mis. label "Esocket0" = total energi 1 soket CPU)
    /// — itu yang paling dekat dengan "power paket CPU" di jalur Windows.
    /// Kalau tidak ketemu (versi driver lain / label beda), fallback ke
    /// `energy1_input` apa adanya.
    pub(super) fn find_socket_energy_input(hwmon_dir: &Path) -> Option<PathBuf> {
        if let Ok(entries) = fs::read_dir(hwmon_dir) {
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let file_name = file_name.to_string_lossy();
                if let Some(idx) = file_name
                    .strip_prefix("energy")
                    .and_then(|s| s.strip_suffix("_label"))
                {
                    if let Ok(label) = fs::read_to_string(entry.path()) {
                        if label.to_lowercase().contains("ocket") {
                            return Some(hwmon_dir.join(format!("energy{idx}_input")));
                        }
                    }
                }
            }
        }
        let fallback = hwmon_dir.join("energy1_input");
        fallback.exists().then_some(fallback)
    }

    /// Cari zona "package" pertama di `/sys/class/powercap` (mis.
    /// `intel-rapl:0`, yang `${name}`-nya berawalan "package") dan kembalikan
    /// path file `energy_uj`-nya.
    ///
    /// Inilah sumber power UTAMA untuk CPU Zen 4+ di kernel mainline modern:
    /// driver `intel_rapl_msr` (bagian dari `CONFIG_INTEL_RAPL`, umumnya
    /// sudah built-in/modprobe otomatis di semua distro) membaca MSR RAPL AMD
    /// (`MSR_PKG_ENERGY_STAT`/`0xC001_029B`, register yang SAMA dengan jalur
    /// Windows proyek ini) dan mengeksposnya sebagai zona paket powercap.
    ///
    /// Zona dalam (mis. `intel-rapl:0:0` yang `${name}`-nya "core") sengaja
    /// di-skip: kita mau power SELURUH paket, bukan cuma bagian core.
    pub(super) fn find_powercap_package_energy() -> Option<PathBuf> {
        let entries = fs::read_dir("/sys/class/powercap").ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            // Node control-type (mis. "intel-rapl") tidak punya energy_uj —
            // yang punya adalah zona (mis. "intel-rapl:0"). Cek-before-skor
            // supaya control-type ikut ter-skip otomatis.
            let energy = path.join("energy_uj");
            if read_u64(&energy).is_none() {
                continue;
            }
            let name = fs::read_to_string(path.join("name")).unwrap_or_default();
            if !name.trim().starts_with("package") {
                continue;
            }
            return Some(energy);
        }
        None
    }

    /// Semua file `powerN_input` di dalam satu folder hwmon (dipakai untuk
    /// `zenpower`, yang bisa expose lebih dari satu rail power terpisah).
    pub(super) fn find_all_power_inputs(hwmon_dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(hwmon_dir) {
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let file_name = file_name.to_string_lossy();
                if file_name.starts_with("power") && file_name.ends_with("_input") {
                    out.push(entry.path());
                }
            }
        }
        out.sort();
        out
    }

    pub(super) fn read_u64(path: &Path) -> Option<u64> {
        fs::read_to_string(path).ok()?.trim().parse().ok()
    }
}

// ---------------------------------------------------------------------------

#[cfg(windows)]
struct Inner {
    pawnio: crate::pawnio::PawnIo,
    energy_unit_joules: Option<f64>,
}

/// State internal Linux: path sysfs yang sudah ditemukan sekali di `new()`
/// (tidak perlu scan ulang `/sys/class/hwmon` tiap sample).
#[cfg(target_os = "linux")]
struct Inner {
    temp_path: Option<std::path::PathBuf>,
    power_source: Option<imp::PowerSource>,
}

/// Monitor suhu + power draw CPU (AMD Ryzen).
///
/// Di platform/CPU yang tidak didukung, semua method gracefully return
/// `None`/`0` — program tetap jalan normal dengan data itu ditampilkan
/// sebagai "N/A".
pub struct CpuSensor {
    #[cfg(any(windows, target_os = "linux"))]
    inner: Option<Inner>,
}

impl CpuSensor {
    /// Inisialisasi sensor. Kalau sensor tidak ditemukan/tidak didukung,
    /// cetak peringatan ke stderr dan lanjut (bukan exit).
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            use crate::pawnio::PawnIo;
            use imp::{read_energy_unit, AMD_MODULE};

            let pawnio = PawnIo::open_with_module(AMD_MODULE);
            if pawnio.is_none() {
                eprintln!(
                    "PERINGATAN: sensor suhu/power CPU tidak tersedia. \
                     Pastikan:\n  1. Driver PawnIO terpasang: winget install namazso.PawnIO\n  \
                     2. CPU adalah AMD Ryzen (Zen1–Zen4 / Family 17h–1Ah)\n  \
                     Baris info akan menampilkan N/A untuk suhu & power."
                );
            }
            let energy_unit_joules = pawnio.as_ref().and_then(read_energy_unit);
            CpuSensor {
                inner: pawnio.map(|pw| Inner {
                    pawnio: pw,
                    energy_unit_joules,
                }),
            }
        }

        #[cfg(target_os = "linux")]
        {
            let temp_path = imp::find_hwmon_dir("k10temp")
                .or_else(|| imp::find_hwmon_dir("zenpower"))
                .map(|d| d.join("temp1_input"));

            // Prioritas sumber power (urutan penting — lihat penjelasan di
            // `imp::PowerSource`):
            //   1. RAPL powercap — satu-satunya yang bekerja di Zen 4+
            //      (Ryzen 7000/8000/9000, termasuk 7500F): driver mainline
            //      intel_rapl_msr yang membaca MSR RAPL AMD.
            //   2. amd_energy hwmon — kernel custom lama yang masih membawa
            //      modul ini (sudah dihapus dari mainline sejak 5.13).
            //   3. zenpower/zenpower3 — HANYA CPU Zen 1-3 (SVI2); di Zen 4+
            //      yang pakai SVI3, driver ini tidak akan pernah bekerja
            //      (bukan masalah konfigurasi, tapi memang tidak mendukung).
            let power_source = imp::find_powercap_package_energy()
                .map(imp::PowerSource::Rapl)
                .or_else(|| {
                    imp::find_hwmon_dir("amd_energy")
                        .and_then(|d| imp::find_socket_energy_input(&d))
                        .filter(|path| imp::read_u64(path).is_some())
                        .map(imp::PowerSource::Energy)
                })
                .or_else(|| {
                    let zp_dir = imp::find_hwmon_dir("zenpower")?;
                    let inputs = imp::find_all_power_inputs(&zp_dir);
                    (!inputs.is_empty()).then_some(imp::PowerSource::Instant(inputs))
                });

            if temp_path.is_none() {
                eprintln!(
                    "PERINGATAN: sensor suhu CPU tidak ditemukan (butuh modul \
                     kernel 'k10temp', biasanya sudah built-in — cek: \
                     ls /sys/class/hwmon/*/name | xargs grep -l k10temp 2>/dev/null, \
                     atau 'sudo modprobe k10temp'). Suhu CPU akan N/A."
                );
            }
            if power_source.is_none() {
                eprintln!(
                    "PERINGATAN: sensor power CPU tidak ditemukan (tidak ada sumber RAPL \
                     terbaca).\n  \
                     Untuk Zen 4+ (Ryzen 7000/7500F dst) jalur yang dipakai program ini \
                     adalah RAPL powercap (/sys/class/powercap/intel-rapl:N/energy_uj) — \
                     driver kernel 'intel_rapl_msr'. Kalau ini Peringatan muncul padahal \
                     CPU-nya Zen 4+, cek:\n  \
                     1. modul RAPL aktif: 'sudo modprobe intel_rapl_msr' (biasanya \
                     otomatis), lalu cek energi kebaca: \
                     'ls /sys/class/powercap/*/energy_uj'\n  \
                     2. file-nya bisa dibaca user biasa (default hanya root; kalau \'cat ...\' \
                     bilang Permission denied, gunakan scripts/root-setup.sh --rapl, lihat README).\n  \
                     Catatan: 'zenpower3' (SVI2) cuma jalan untuk Zen 1-3, TIDAK \
                     mendukung Zen 4+ yang pakai SVI3; 'amd_energy' sudah dihapus dari \
                     kernel mainline sejak 5.13. Power CPU akan N/A sampai ada sumber yang \
                     terbaca."
                );
            }
            CpuSensor {
                inner: Some(Inner {
                    temp_path,
                    power_source,
                }),
            }
        }

        #[cfg(target_os = "macos")]
        {
            // SMC tidak butuh state per-instance, tapi kita tetap cek sekali di
            // sini supaya pengguna dapat pesan jelas kalau VirtualSMC belum
            // terpasang, alih-alih diam-diam menampilkan N/A.
            if !crate::smc_macos::smc_available() {
                eprintln!(
                    "PERINGATAN: SMC tidak bisa dibuka — sensor suhu CPU tidak tersedia. \
                     Di Hackintosh pastikan VirtualSMC + SMCAMDProcessor terpasang dan \
                     dijalankan (Lilu, VirtualSMC, SMCAMDProcessor)."
                );
            }
            // SMC dibaca lewat fungsi global, jadi tidak ada state yang perlu
            // disimpan di `inner`.
            CpuSensor {}
        }

        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        CpuSensor {}
    }

    /// Suhu paket CPU dalam °C. `None` kalau sensor tidak tersedia.
    pub fn get_temp_c(&self) -> Option<f32> {
        #[cfg(windows)]
        {
            use imp::{MutexGuard, SMN_THM_TCON_CUR_TMP};
            let inner = self.inner.as_ref()?;
            let _guard = MutexGuard::acquire_pci()?;
            let raw = inner
                .pawnio
                .execute("ioctl_read_smn", &[SMN_THM_TCON_CUR_TMP], 1)?
                .first()
                .map(|&v| v as u32)?;

            // Decode dari LibreHardwareMonitor Amd17Cpu.cs:
            //   bit [31:21] = suhu × 0.125 °C
            //   bit 19 ("range select") atau bit [17:16] keduanya set ("Tj select")
            //   → kurangi 49 °C dari nilai mentah
            let range_sel = raw & 0x0008_0000 != 0;
            let tj_sel = raw & 0x0003_0000 == 0x0003_0000;
            let mut milli_c = (raw >> 21) as i32 * 125;
            if range_sel || tj_sel {
                milli_c -= 49_000;
            }
            return Some((milli_c as f32 / 1000.0).max(0.0));
        }

        #[cfg(target_os = "linux")]
        {
            let inner = self.inner.as_ref()?;
            let path = inner.temp_path.as_ref()?;
            let milli_c = imp::read_u64(path)? as f32;
            return Some(milli_c / 1000.0);
        }

        #[cfg(target_os = "macos")]
        {
            // Suhu CPU lewat key SMC (TC0P dan sejenisnya), yang diisi oleh
            // VirtualSMC + SMCAMDProcessor di Hackintosh, atau firmware Apple
            // di Mac Intel asli. Lihat src/smc_macos.rs.
            return crate::smc_macos::cpu_temp_c()
                .or_else(|| crate::amd_pm_macos::shared_client()?.metrics().ok()?.temp_c);
        }

        #[allow(unreachable_code)]
        None
    }

    /// An unreadable counter must never be treated as a measured zero.
    pub fn sample_energy(&self) -> Option<u64> {
        #[cfg(windows)]
        {
            let raw = self.inner.as_ref()?.pawnio.execute(
                "ioctl_read_msr",
                &[imp::MSR_PKG_ENERGY_STAT],
                1,
            )?;
            Some(*raw.first()? & 0xFFFF_FFFF)
        }
        #[cfg(target_os = "linux")]
        match self.inner.as_ref()?.power_source.as_ref()? {
            imp::PowerSource::Energy(path) | imp::PowerSource::Rapl(path) => imp::read_u64(path),
            imp::PowerSource::Instant(_) => None,
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        None
    }

    pub fn calc_power_watts(
        &self,
        prev: Option<u64>,
        current: Option<u64>,
        delta_ms: u64,
    ) -> Option<f32> {
        #[cfg(windows)]
        let joules = {
            let unit = self.inner.as_ref()?.energy_unit_joules?;
            (current? as u32).wrapping_sub(prev? as u32) as f64 * unit
        };
        #[cfg(target_os = "linux")]
        let joules = {
            let source = self.inner.as_ref()?.power_source.as_ref()?;
            if let imp::PowerSource::Instant(paths) = source {
                let total = paths
                    .iter()
                    .try_fold(0u64, |sum, p| sum.checked_add(imp::read_u64(p)?))?;
                return Some(total as f32 / 1_000_000.);
            }
            let (prev, current) = (prev?, current?);
            let delta = if let Some(value) = current.checked_sub(prev) {
                value
            } else if let imp::PowerSource::Rapl(path) = source {
                let range = imp::read_u64(&path.with_file_name("max_energy_range_uj"))?;
                // Only accept a single wrap close to the hardware boundary.
                if prev < range - range / 4 || current > range / 4 {
                    return None;
                }
                range.checked_sub(prev)?.checked_add(current)?
            } else {
                return None;
            };
            delta as f64 / 1_000_000.
        };
        #[cfg(any(windows, target_os = "linux"))]
        {
            let watts = joules * 1000. / delta_ms as f64;
            (watts > 0. && watts <= 9999.).then_some(watts as f32)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = (prev, current, delta_ms);
            #[cfg(target_os = "macos")]
            return crate::amd_pm_macos::shared_client()?
                .metrics()
                .ok()?
                .power_w;
            #[cfg(not(target_os = "macos"))]
            None
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn rapl_wrap_and_missing_read() {
    let dir = std::env::temp_dir().join(format!("trofeo-rapl-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let p = dir.join("energy_uj");
    std::fs::write(&p, "10000000").unwrap();
    std::fs::write(dir.join("max_energy_range_uj"), "65000000000").unwrap();
    let s = CpuSensor {
        inner: Some(Inner {
            temp_path: None,
            power_source: Some(imp::PowerSource::Rapl(p.clone())),
        }),
    };
    let wrapped = s.calc_power_watts(Some(64990000000), s.sample_energy(), 500);
    assert_eq!(
        s.calc_power_watts(Some(50000000), s.sample_energy(), 500),
        None
    );
    assert_eq!(s.calc_power_watts(None, s.sample_energy(), 500), None);
    assert_eq!(
        s.calc_power_watts(Some(5000000), s.sample_energy(), 500),
        Some(10.)
    );
    std::fs::remove_file(p).unwrap();
    let missing = s.calc_power_watts(Some(10000000), s.sample_energy(), 500);
    std::fs::remove_file(dir.join("max_energy_range_uj")).unwrap();
    std::fs::remove_dir(dir).unwrap();
    assert!(
        wrapped.is_some_and(|x| (x - 40.).abs() < 0.01) && missing.is_none(),
        "wrapped={wrapped:?}, missing={missing:?}"
    );
}

#[derive(Clone, Copy)]
pub struct EnergySample {
    value: u64,
    at: std::time::Instant,
}

impl CpuSensor {
    pub fn energy_reading(&self) -> Option<EnergySample> {
        Some(EnergySample {
            value: self.sample_energy()?,
            at: std::time::Instant::now(),
        })
    }

    pub fn watts_between(
        &self,
        start: Option<EnergySample>,
        end: Option<EnergySample>,
    ) -> Option<f32> {
        let (Some(start), Some(end)) = (start, end) else {
            return self.calc_power_watts(None, None, 0);
        };
        self.calc_power_watts(
            Some(start.value),
            Some(end.value),
            end.at.checked_duration_since(start.at)?.as_millis() as u64,
        )
    }
}
