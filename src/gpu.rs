//! Pemakaian GPU (persen, total).
//!
//! - **Windows**: performance counter bawaan ("GPU Engine", tersedia sejak
//!   Windows 10 1803+ dengan driver WDDM 2.4+). CATATAN JUJUR: Windows tidak
//!   punya satu angka resmi "total GPU usage" lewat PDH — yang ada adalah
//!   utilization per "engine" (3D, Copy, Video Decode, dst.) per proses. Di
//!   sini kita jumlahkan semua instance bertipe `engtype_3d`, pendekatan
//!   umum dipakai banyak tool monitoring pihak ketiga dan biasanya paling
//!   dekat dengan angka "GPU %" di Task Manager.
//! - **Linux**: driver kernel `amdgpu` mengekspos angka ini LANGSUNG (sudah
//!   dihitung driver, bukan estimasi kita) lewat
//!   `/sys/class/drm/cardN/device/gpu_busy_percent` — cukup baca satu file
//!   teks, jauh lebih sederhana daripada jalur PDH di Windows. Path
//!   ditemukan sekali saat `new()` (cari card dengan PCI vendor ID `0x1002` =
//!   AMD/ATI), lalu dipakai ulang tiap `sample()`.
//!
//! Suhu GPU SENGAJA TIDAK diimplementasikan di sini — lihat `gpu_amd.rs`
//! (ADL di Windows, hwmon di Linux) untuk itu.

#[cfg(windows)]
mod imp {
    use windows::core::w;
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    };

    pub struct GpuMonitor {
        // Handle PDH direpresentasikan sebagai `isize` mentah di crate
        // `windows` 0.58 (bukan tipe `PDH_HQUERY`/`PDH_HCOUNTER` terpisah).
        query: isize,
        counter: isize,
        // Counter tipe rate/utilization PDH butuh minimal 2 sample sebelum
        // nilainya valid — sample pertama selalu dibuang.
        primed: bool,
    }

    impl Drop for GpuMonitor {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }

    impl GpuMonitor {
        pub fn new() -> anyhow::Result<Self> {
            unsafe {
                let mut query: isize = 0;
                let status = PdhOpenQueryW(None, 0, &mut query);
                if status != 0 {
                    anyhow::bail!("PdhOpenQueryW gagal (kode {status:#x})");
                }

                let mut counter: isize = 0;
                // Wildcard "(*)" pada instance -> dibaca sebagai array berisi
                // SEMUA instance engine GPU (per proses, per jenis engine)
                // yang aktif saat itu.
                let path = w!(r"\GPU Engine(*)\Utilization Percentage");
                let status = PdhAddEnglishCounterW(query, path, 0, &mut counter);
                if status != 0 {
                    PdhCloseQuery(query);
                    anyhow::bail!(
                        "PdhAddEnglishCounterW gagal (kode {status:#x}) — OS/driver mungkin \
                         tidak menyediakan counter 'GPU Engine' (butuh Windows 10 1803+ & WDDM 2.4+)"
                    );
                }

                Ok(Self {
                    query,
                    counter,
                    primed: false,
                })
            }
        }

        /// Total pemakaian GPU (0.0-100.0), atau `Ok(0.0)` selama belum ada
        /// aktivitas GPU 3D terdeteksi / sample pertama.
        pub fn sample(&mut self) -> anyhow::Result<f32> {
            unsafe {
                let status = PdhCollectQueryData(self.query);
                if status != 0 {
                    anyhow::bail!("PdhCollectQueryData gagal (kode {status:#x})");
                }

                if !self.primed {
                    self.primed = true;
                    return Ok(0.0);
                }

                let mut buffer_size: u32 = 0;
                let mut item_count: u32 = 0;
                // Panggilan pertama sengaja dibiarkan gagal (buffer belum
                // dialokasikan) cuma untuk mendapatkan ukuran buffer yang
                // dibutuhkan lewat `buffer_size`.
                let _ = PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut buffer_size,
                    &mut item_count,
                    None,
                );
                if buffer_size == 0 {
                    return Ok(0.0);
                }

                // PDH writes an aligned array followed by the counter names.
                let count = (buffer_size as usize)
                    .div_ceil(std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
                let mut buffer = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); count];
                let items_ptr = buffer.as_mut_ptr();
                let status = PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut buffer_size,
                    &mut item_count,
                    Some(items_ptr),
                );
                if status != 0 {
                    anyhow::bail!("PdhGetFormattedCounterArrayW gagal (kode {status:#x})");
                }

                let items = buffer
                    .get(..item_count as usize)
                    .ok_or_else(|| anyhow::anyhow!("Invalid PDH counter count"))?;
                let mut total = 0.0f64;
                for item in items {
                    if item.szName.is_null() || item.FmtValue.CStatus > 1 {
                        continue;
                    }
                    let name = item.szName.to_string().unwrap_or_default();
                    if name.to_ascii_lowercase().contains("engtype_3d") {
                        total += item.FmtValue.Anonymous.doubleValue;
                    }
                }
                Ok(total.clamp(0.0, 100.0) as f32)
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::fs;
    use std::path::PathBuf;

    // Select once so hwmon and load always refer to the same DRM device.
    pub(crate) fn selected_device() -> Option<&'static PathBuf> {
        static SELECTED: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
        SELECTED
            .get_or_init(|| select(std::path::Path::new("/sys/class/drm")))
            .as_ref()
    }
    fn select(root: &std::path::Path) -> Option<PathBuf> {
        fs::read_dir(root)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                name.to_str()?.strip_prefix("card")?.parse::<u32>().ok()?;
                let device = entry.path().join("device");
                if !fs::read_to_string(device.join("vendor"))
                    .ok()?
                    .trim()
                    .eq_ignore_ascii_case("0x1002")
                {
                    return None;
                }
                device.canonicalize().ok()
            })
            .min_by_key(|p| {
                (
                    !p.join("gpu_busy_percent").exists(),
                    !p.join("hwmon").exists(),
                    p.clone(),
                )
            })
    }
    #[test]
    fn prefer_one_adapter_with_both_sensors() {
        let root = std::env::temp_dir().join(format!("trofeo-drm-{}", std::process::id()));
        for i in 0..3 {
            let d = root.join(format!("card{i}/device"));
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("vendor"), "0x1002").unwrap();
            if i != 0 {
                fs::write(d.join("gpu_busy_percent"), "1").unwrap();
            }
            if i != 1 {
                fs::create_dir_all(d.join("hwmon")).unwrap();
            }
        }
        assert!(select(&root).unwrap().ends_with("card2/device"));
        fs::remove_dir_all(root).unwrap();
    }
    pub struct GpuMonitor {
        busy_path: Option<PathBuf>,
    }

    impl GpuMonitor {
        pub fn new() -> anyhow::Result<Self> {
            let busy_path = selected_device()
                .map(|p| p.join("gpu_busy_percent"))
                .filter(|p| p.exists());
            if busy_path.is_none() {
                eprintln!(
                    "PERINGATAN: GPU usage tidak tersedia — tidak ketemu \
                     /sys/class/drm/card*/device/gpu_busy_percent untuk GPU AMD \
                     (driver kernel amdgpu). Baris info akan menampilkan N/A."
                );
            }
            Ok(Self { busy_path })
        }

        /// Total pemakaian GPU (0.0-100.0) — sudah dihitung langsung oleh
        /// driver kernel amdgpu, tinggal dibaca.
        pub fn sample(&mut self) -> anyhow::Result<f32> {
            let path = self
                .busy_path
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("no GPU usage sensor"))?;
            let pct: f32 = fs::read_to_string(path)?.trim().parse()?;
            Ok(pct.clamp(0.0, 100.0))
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    //! GPU usage di macOS diambil dari `PerformanceStatistics` milik driver AMD
    //! (`GPU Activity(%)`) — angka yang sudah dihitung driver itu sendiri, jadi
    //! bukan estimasi kita. Di-cache sebentar di `amd_gpu_macos::read()` supaya
    //! `gpu_amd.rs` yang dipanggil pada loop refresh yang sama tidak mengulang
    //! `ioreg`.
    //!
    //! Untuk GPU Intel/NVIDIA tidak ada sumber yang setara di IOKit registry,
    //! jadi hasilnya `Ok(0.0)` — sama dengan stub platform lain.

    pub struct GpuMonitor {
        supported: bool,
    }

    impl GpuMonitor {
        pub fn new() -> anyhow::Result<Self> {
            Ok(Self {
                supported: crate::amd_gpu_macos::driver_present(),
            })
        }

        pub fn sample(&mut self) -> anyhow::Result<f32> {
            anyhow::ensure!(self.supported, "GPU unavailable");
            crate::amd_gpu_macos::read()
                .and_then(|s| s.activity_pct)
                .map(|pct| pct as f32)
                .ok_or_else(|| anyhow::anyhow!("GPU usage unavailable"))
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    /// Stub platform lain: GPU usage tidak tersedia, selalu `Ok(0.0)`.
    pub struct GpuMonitor;

    impl GpuMonitor {
        pub fn new() -> anyhow::Result<Self> {
            Ok(Self)
        }

        pub fn sample(&mut self) -> anyhow::Result<f32> {
            Ok(0.0)
        }
    }
}

pub use imp::GpuMonitor;

#[cfg(target_os = "linux")]
pub(crate) use imp::selected_device;
