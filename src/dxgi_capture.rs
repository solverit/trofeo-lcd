//! Modul penangkap tampilan monitor (Desktop Duplication API via DXGI & Direct3D 11).
//!
//! Dirancang khusus untuk menangkap layar desktop atau monitor virtual (misal
//! Virtual Display Driver beresolusi 1920x462) dengan akselerasi GPU,
//! latensi minimal, dan konversi cepat ke `Framebuffer` RGB888.

#[cfg(any(test, windows))]
mod desktop {
    use crate::{Framebuffer, Resolution, Rotation};
    use anyhow::{ensure, Result};

    #[derive(Debug, Clone)]
    pub struct Output {
        pub index: usize,
        pub adapter_name: String,
        pub device_name: String,
        pub width: u32,
        pub height: u32,
        pub is_attached: bool,
        pub identity: (i32, u32, usize),
    }

    impl Output {
        pub fn same_monitor(&self, other: &Self) -> bool {
            self.is_attached
                && self.identity == other.identity
                && self.device_name == other.device_name
        }
    }

    pub fn select(outputs: &[Output], index: Option<usize>, size: Resolution) -> Result<usize> {
        let mut matches = outputs.iter().filter(|o| {
            o.is_attached
                && match index {
                    Some(i) => o.index == i,
                    None => o.width == size.width && o.height == size.height,
                }
        });
        let Some(chosen) = matches.next() else {
            anyhow::bail!(
                "No matching active display. Check --list-displays and specify --display."
            );
        };
        ensure!(
            matches.next().is_none(),
            "Multiple matching displays. Specify --display."
        );
        Ok(chosen.index)
    }

    // The acquired texture is always in the unrotated coordinate system.
    pub fn convert(
        data: &[u8],
        pitch: usize,
        size: Resolution,
        rotation: Rotation,
        fb: &mut Framebuffer,
    ) {
        let (w, h) = (size.width as usize, size.height as usize);
        let (dw, dh) = (fb.width() as usize, fb.height() as usize);
        for (dy, row) in fb.as_bytes_mut().chunks_exact_mut(dw * 3).enumerate() {
            let y = dy * h / dh;
            for (dx, pixel) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let x = dx * w / dw;
                let (sx, sy) = match rotation {
                    Rotation::Deg90 => (y, w - 1 - x),
                    Rotation::Deg180 => (w - 1 - x, h - 1 - y),
                    Rotation::Deg270 => (h - 1 - y, x),
                    _ => (x, y),
                };
                let p = sy * pitch + sx * 4;
                *pixel = [data[p + 2], data[p + 1], data[p]];
            }
        }
    }

    #[derive(Default)]
    pub struct Pointer {
        pub position: Option<(i32, i32)>,
        pub kind: u32,
        pub width: usize,
        pub height: usize,
        pub pitch: usize,
        pub data: Vec<u8>,
    }
    impl Pointer {
        pub fn draw(&self, fb: &mut Framebuffer, size: Resolution) {
            let Some((x, y)) = self.position else {
                return;
            };
            // DXGI monochrome shapes contain stacked AND and XOR masks.
            let (rows, stride) = match self.kind {
                1 => (self.height / 2, self.width.div_ceil(8)),
                2 | 4 => (self.height, self.width.saturating_mul(4)),
                _ => return,
            };
            if self.pitch < stride || self.pitch.saturating_mul(self.height) > self.data.len() {
                return;
            }
            let (dw, dh) = (fb.width() as usize, fb.height() as usize);
            let (w, h) = (size.width as usize, size.height as usize);
            let left = (x.max(0) as usize * dw).div_ceil(w);
            let right =
                ((x as i64 + self.width as i64).clamp(0, w as i64) as usize * dw).div_ceil(w);
            for dy in 0..dh {
                let v = (dy * h / dh) as i64 - y as i64;
                if v < 0 || v >= rows as i64 {
                    continue;
                }
                let base = v as usize * self.pitch;
                for dx in left..right {
                    let u = ((dx * w / dw) as i64 - x as i64) as usize;
                    let dest = (dy * dw + dx) * 3;
                    let rgb = &mut fb.as_bytes_mut()[dest..dest + 3];
                    if self.kind == 1 {
                        let bit = 128 >> (u % 8);
                        let offset = base + u / 8;
                        if self.data[offset] & bit == 0 {
                            rgb.fill(0);
                        }
                        if self.data[offset + rows * self.pitch] & bit != 0 {
                            for c in rgb {
                                *c ^= 255;
                            }
                        }
                    } else {
                        let bgra = &self.data[base + 4 * u..][..4];
                        let a = bgra[3] as u16;
                        for (c, &src) in rgb.iter_mut().zip(bgra[..3].iter().rev()) {
                            *c = match self.kind {
                                4 if a == 255 => *c ^ src,
                                4 => src,
                                _ => ((src as u16 * a + *c as u16 * (255 - a) + 127) / 255) as u8,
                            };
                        }
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
pub mod windows_dxgi {
    use anyhow::{bail, Context, Result};
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
        D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
        IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
        DXGI_OUTDUPL_FRAME_INFO,
    };

    use crate::Framebuffer;

    pub use super::desktop::Output as DisplayInfo;
    use super::desktop::{self, Pointer};
    use crate::{Resolution, Rotation};
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_ROTATE90,
    };
    use windows::Win32::Graphics::Dxgi::{IDXGIOutput, DXGI_OUTDUPL_POINTER_SHAPE_INFO};

    /// Hasil dari pemanggilan `acquire_next_frame`.
    #[derive(Debug, PartialEq, Eq)]
    pub enum CaptureResult {
        /// Frame baru berhasil ditangkap dan disalin ke `Framebuffer`.
        NewFrame,
        /// Tidak ada perubahan tampilan / timeout (layar diam).
        Timeout,
        /// Akses DXGI terputus (mode display berubah, UAC, sleep/wake); perlu reinit.
        NeedsReinit,
    }

    /// Mengambil daftar seluruh display monitor yang terhubung di sistem.
    pub fn list_displays() -> Result<Vec<DisplayInfo>> {
        Ok(enumerate()?.into_iter().map(|(info, _, _)| info).collect())
    }

    type Entry = (DisplayInfo, IDXGIAdapter1, IDXGIOutput);
    fn enumerate() -> Result<Vec<Entry>> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut list = Vec::new();
        let mut display_idx = 0;

        let mut adapter_idx = 0;
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(adapter_idx) } {
            adapter_idx += 1;
            let desc = unsafe { adapter.GetDesc1()? };
            let adapter_name = String::from_utf16_lossy(
                &desc.Description[..desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len())],
            );

            let mut output_idx = 0;
            while let Ok(output) = unsafe { adapter.EnumOutputs(output_idx) } {
                output_idx += 1;
                let out_desc = unsafe { output.GetDesc()? };

                let device_name = String::from_utf16_lossy(
                    &out_desc.DeviceName[..out_desc
                        .DeviceName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(out_desc.DeviceName.len())],
                );

                let rect = out_desc.DesktopCoordinates;
                let width = (rect.right - rect.left).unsigned_abs();
                let height = (rect.bottom - rect.top).unsigned_abs();

                list.push((
                    DisplayInfo {
                        identity: (
                            desc.AdapterLuid.HighPart,
                            desc.AdapterLuid.LowPart,
                            out_desc.Monitor.0 as usize,
                        ),
                        index: display_idx,
                        adapter_name: adapter_name.clone(),
                        device_name,
                        width,
                        height,
                        is_attached: out_desc.AttachedToDesktop.as_bool(),
                    },
                    adapter.clone(),
                    output,
                ));
                display_idx += 1;
            }
        }

        Ok(list)
    }

    /// Sesi penangkap layar DXGI Output Duplication.
    pub struct DxgiSession {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        duplication: IDXGIOutputDuplication,
        staging_texture: Option<ID3D11Texture2D>,
        output: DisplayInfo,

        rotation: Rotation,
        pointer: Pointer,
        desktop: Option<Framebuffer>,
    }

    impl DxgiSession {
        pub fn new(display_index: Option<usize>) -> Result<Self> {
            Self::for_resolution(display_index, crate::TROFEO_VISION_9_16)
        }

        pub fn for_resolution(
            display_index: Option<usize>,
            resolution: crate::Resolution,
        ) -> Result<Self> {
            let mut entries = enumerate()?;
            let displays: Vec<_> = entries.iter().map(|e| e.0.clone()).collect();
            let index = desktop::select(&displays, display_index, resolution)?;
            Self::init_display(entries.swap_remove(index))
        }

        // Do not follow a reused enumeration index after topology changes.
        pub fn reopen(self) -> Result<Self> {
            let chosen = self.output.clone();
            drop(self);
            let entry = enumerate()?
                .into_iter()
                .find(|e| e.0.same_monitor(&chosen))
                .context("Original display unavailable. Select it again with --display.")?;
            Self::init_display(entry)
        }

        fn init_display((output, adapter, handle): Entry) -> Result<Self> {
            let output1: IDXGIOutput1 = handle.cast()?;
            // Inisialisasi D3D11 Device
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;

            let adapter_base: IDXGIAdapter = adapter.cast()?;
            unsafe {
                D3D11CreateDevice(
                    Some(&adapter_base),
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    D3D11_CREATE_DEVICE_FLAG(0),
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .context("Gagal membuat D3D11 Device untuk DXGI Duplication")?;
            }

            let device = device.unwrap();
            let context = context.unwrap();

            // Duplikasi output
            let duplication = unsafe {
                output1.DuplicateOutput(&device)
                    .context("Gagal menduplikasi output DXGI (DuplicateOutput). Pastikan monitor aktif dan driver mendukung DXGI Duplication.")?
            };

            let mode = unsafe { duplication.GetDesc() };
            let rotation = match mode.Rotation {
                DXGI_MODE_ROTATION_ROTATE90 => Rotation::Deg90,
                DXGI_MODE_ROTATION_ROTATE180 => Rotation::Deg180,
                DXGI_MODE_ROTATION_ROTATE270 => Rotation::Deg270,
                _ => Rotation::Deg0,
            };
            Ok(Self {
                device,
                context,
                duplication,
                staging_texture: None,
                output,
                rotation,
                pointer: Pointer::default(),
                desktop: None,
            })
        }

        pub fn src_resolution(&self) -> (u32, u32) {
            (self.output.width, self.output.height)
        }

        pub fn display_index(&self) -> usize {
            self.output.index
        }

        /// Coba tangkap frame berikutnya dengan batas waktu `timeout_ms`.
        /// Jika ada frame baru, isi data ke `fb` (dikonversi/diskalakan ke ukuran `fb`).
        pub fn acquire_next_frame(
            &mut self,
            timeout_ms: u32,
            fb: &mut Framebuffer,
        ) -> Result<CaptureResult> {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;

            let hr = unsafe {
                self.duplication
                    .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
            };

            if let Err(e) = hr {
                let code = e.code().0 as u32;
                if code == DXGI_ERROR_WAIT_TIMEOUT.0 as u32 {
                    return Ok(CaptureResult::Timeout);
                }
                if code == DXGI_ERROR_ACCESS_LOST.0 as u32 {
                    return Ok(CaptureResult::NeedsReinit);
                }
                return Err(e.into());
            }

            let result = self.process(frame_info, resource, fb);
            if let Err(e) = unsafe { self.duplication.ReleaseFrame() } {
                if e.code() == DXGI_ERROR_ACCESS_LOST {
                    return Ok(CaptureResult::NeedsReinit);
                }
                return Err(e.into());
            }
            result
        }

        fn process(
            &mut self,
            info: DXGI_OUTDUPL_FRAME_INFO,
            resource: Option<windows::Win32::Graphics::Dxgi::IDXGIResource>,
            fb: &mut Framebuffer,
        ) -> Result<CaptureResult> {
            if info.LastMouseUpdateTime != 0 {
                let pos = info.PointerPosition;
                self.pointer.position = pos
                    .Visible
                    .as_bool()
                    .then_some((pos.Position.x, pos.Position.y));
            }
            if info.PointerShapeBufferSize > 0 {
                let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                let mut required = 0;
                let mut data = vec![0; info.PointerShapeBufferSize as usize];
                unsafe {
                    self.duplication.GetFramePointerShape(
                        info.PointerShapeBufferSize,
                        data.as_mut_ptr().cast(),
                        &mut required,
                        &mut shape,
                    )?;
                }
                data.truncate(required as usize);
                self.pointer = Pointer {
                    position: self.pointer.position,
                    kind: shape.Type,
                    width: shape.Width as usize,
                    height: shape.Height as usize,
                    pitch: shape.Pitch as usize,
                    data,
                };
            }
            let size = Resolution::new(self.output.width, self.output.height);
            let changed_size = self
                .desktop
                .as_ref()
                .is_none_or(|buf| buf.width() != fb.width() || buf.height() != fb.height());
            if info.AccumulatedFrames != 0 || changed_size {
                let Some(resource) = resource else {
                    return Ok(CaptureResult::Timeout);
                };
                let texture: ID3D11Texture2D = resource.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe {
                    texture.GetDesc(&mut desc);
                }
                let logical = if matches!(self.rotation, Rotation::Deg90 | Rotation::Deg270) {
                    (desc.Height, desc.Width)
                } else {
                    (desc.Width, desc.Height)
                };
                if logical != self.src_resolution()
                    || desc.Width == 0
                    || desc.Height == 0
                    || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                {
                    return Ok(CaptureResult::NeedsReinit);
                }
                // Use the surface dimensions, including when Windows rotates the desktop.
                if self.staging_texture.is_none() {
                    desc.Usage = D3D11_USAGE_STAGING;
                    desc.BindFlags = 0;
                    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    desc.MiscFlags = 0;
                    unsafe {
                        self.device.CreateTexture2D(
                            &desc,
                            None,
                            Some(&mut self.staging_texture),
                        )?;
                    }
                }
                let staging = self
                    .staging_texture
                    .as_ref()
                    .context("missing DXGI staging texture")?;
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                unsafe {
                    self.context.CopyResource(staging, &texture);
                    self.context
                        .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                }
                let pitch = mapped.RowPitch as usize;
                if mapped.pData.is_null() || pitch < desc.Width as usize * 4 {
                    unsafe {
                        self.context.Unmap(staging, 0);
                    }
                    bail!("Invalid DXGI row pitch");
                }
                if changed_size {
                    self.desktop = Some(Framebuffer::new(Resolution::new(fb.width(), fb.height())));
                }
                // Only expose the mapped texture until Unmap, excluding final row padding.
                let len = (desc.Height as usize - 1) * pitch + desc.Width as usize * 4;
                let pixels = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), len) };
                desktop::convert(
                    pixels,
                    pitch,
                    size,
                    self.rotation,
                    self.desktop.as_mut().unwrap(),
                );
                unsafe {
                    self.context.Unmap(staging, 0);
                }
            }
            fb.as_bytes_mut()
                .copy_from_slice(self.desktop.as_ref().unwrap().as_bytes());
            self.pointer.draw(fb, size);
            Ok(CaptureResult::NewFrame)
        }
    }
}

#[cfg(windows)]
pub use windows_dxgi::*;

#[cfg(not(windows))]
pub mod dummy {
    use crate::Framebuffer;
    use anyhow::{bail, Result};

    #[derive(Debug, Clone)]
    pub struct DisplayInfo {
        pub index: usize,
        pub adapter_name: String,
        pub device_name: String,
        pub width: u32,
        pub height: u32,
        pub is_attached: bool,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub enum CaptureResult {
        NewFrame,
        Timeout,
        NeedsReinit,
    }

    pub fn list_displays() -> Result<Vec<DisplayInfo>> {
        bail!("DXGI Desktop Duplication hanya tersedia di sistem operasi Windows.")
    }

    pub struct DxgiSession;

    impl DxgiSession {
        pub fn reopen(self) -> Result<Self> {
            bail!("DXGI requires Windows")
        }
        pub fn new(_display_index: Option<usize>) -> Result<Self> {
            Self::for_resolution(_display_index, crate::TROFEO_VISION_9_16)
        }

        pub fn for_resolution(
            _display_index: Option<usize>,
            _resolution: crate::Resolution,
        ) -> Result<Self> {
            bail!("DXGI Desktop Duplication hanya tersedia di sistem operasi Windows.")
        }

        pub fn src_resolution(&self) -> (u32, u32) {
            (1920, 462)
        }

        pub fn display_index(&self) -> usize {
            0
        }

        pub fn acquire_next_frame(
            &mut self,
            _timeout_ms: u32,
            _fb: &mut Framebuffer,
        ) -> Result<CaptureResult> {
            bail!("DXGI Desktop Duplication hanya tersedia di sistem operasi Windows.")
        }
    }
}

#[cfg(not(windows))]
pub use dummy::*;

#[cfg(test)]
mod tests {
    use super::desktop::*;
    use crate::{Framebuffer, Resolution, Rotation};
    #[test]
    fn only_a_unique_attached_match_is_automatic() {
        let size = Resolution::new(640, 172);
        let mut a = Output {
            index: 0,
            adapter_name: "adapter".into(),
            device_name: "a".into(),
            width: 640,
            height: 172,
            is_attached: false,
            identity: (0, 1, 2),
        };
        assert!(select(&[a.clone()], Some(0), size).is_err());
        a.is_attached = true;
        assert!(select(&[a.clone()], None, Resolution::new(800, 600)).is_err());
        let b = Output {
            index: 1,
            device_name: "b".into(),
            ..a.clone()
        };
        assert!(select(&[a.clone(), b.clone()], None, size).is_err());
        assert_eq!(select(&[a.clone()], None, size).unwrap(), 0);
        assert!(Output {
            index: 1,
            ..a.clone()
        }
        .same_monitor(&a));
        assert!(!b.same_monitor(&a));
        assert_eq!(a.adapter_name, "adapter");
    }

    #[test]
    fn rotated_padded_surface() {
        let raw = [
            0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 5, 0, 0, 0, 6, 0,
        ];
        for (rotation, w, h, want) in [
            (Rotation::Deg0, 3, 2, [1, 2, 3, 4, 5, 6]),
            (Rotation::Deg90, 2, 3, [4, 1, 5, 2, 6, 3]),
            (Rotation::Deg180, 3, 2, [6, 5, 4, 3, 2, 1]),
            (Rotation::Deg270, 2, 3, [3, 6, 2, 5, 1, 4]),
        ] {
            let size = Resolution::new(w, h);
            let mut fb = Framebuffer::new(size);
            convert(&raw, 16, size, rotation, &mut fb);
            assert_eq!(
                fb.as_bytes().iter().step_by(3).copied().collect::<Vec<_>>(),
                want
            );
        }
    }

    #[test]
    fn pointer_clipping_and_masks() {
        let size = Resolution::new(2, 1);
        let mut fb = Framebuffer::new(size);
        let mut cursor = Pointer {
            position: Some((-1, 0)),
            width: 2,
            height: 1,
            kind: 2,
            pitch: 8,
            data: vec![0, 0, 0, 0, 0, 0, 255, 128],
        };
        cursor.draw(&mut fb, size);
        assert_eq!(fb.as_bytes(), [128, 0, 0, 0, 0, 0]);
        cursor.kind = 4;
        cursor.data[7] = 255;
        cursor.draw(&mut fb, size);
        assert_eq!(fb.as_bytes()[0], 127);
        cursor = Pointer {
            position: Some((0, 0)),
            width: 2,
            height: 2,
            kind: 1,
            pitch: 1,
            data: vec![128, 192],
        };
        cursor.draw(&mut fb, size);
        assert_eq!(fb.as_bytes(), [128, 255, 255, 255, 255, 255]);
    }
}
