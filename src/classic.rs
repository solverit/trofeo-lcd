//! Classic adaptive views. All readings and wall time are supplied by the caller.
use super::{
    background, dashboard, fit_text_scale, format_freq_mhz, format_uptime, is_portrait,
    level_color, sensors::Readings, ColorMode, Framebuffer, Local, Marquee, Palette, Rotation,
    MARQUEE_GAP, STATUS_TEXT_SCALE,
};
#[cfg(test)]
use super::{png_save, sensors, Resolution, Theme};
pub(super) fn classic_top(width: u32) -> u32 {
    if width < 320 {
        80
    } else if width < 600 {
        120
    } else if width < 1000 {
        56
    } else {
        100
    }
}

pub(super) fn draw_bars(
    fb: &mut Framebuffer,
    heights: &[f32],
    color_mode: ColorMode,
    rotation: Rotation,
) {
    let width = fb.width();
    let area_top = classic_top(width);
    let area_height = fb.height().saturating_sub(area_top + 10);
    if heights.is_empty() {
        return;
    }
    let gap = if is_portrait(rotation) { 2 } else { 3 };
    let gap = gap.min(width.saturating_sub(heights.len() as u32) / (heights.len() as u32 + 1));
    let total_gap = gap * (heights.len() as u32 + 1);
    let bar_width = (width.saturating_sub(total_gap)) / heights.len() as u32;

    let mut x = gap;
    for &h in heights {
        let bar_h = (area_height as f32 * h).round() as u32;
        let y = area_top + (area_height - bar_h);

        let (r, g, b) = level_color(h, color_mode);
        fb.fill_rect(x, y, bar_width, bar_h, r, g, b);

        x += bar_width + gap;
    }
}

/// Dashboard grid: 4 kotak (FPS, GPU, CPU, RAM) sejajar — pengganti bar EQ/jam
/// saat `gaming_mode` aktif (GPU usage > 50%, lihat main loop). Baris info
/// kecil (`draw_status_lines`) tetap tampil terpisah di atas seperti biasa.
///
/// Tiap kotak: label kecil di atas, angka besar di tengah, detail kecil di
/// bawah. Dipilih dari 3 opsi tampilan yang diajukan (angka besar+gauge,
/// grafik history, dashboard grid) — user pilih grid.
pub(super) fn draw_game_dashboard(
    fb: &mut Framebuffer,
    data: &Readings,
    palette: Palette,
    rotation: Rotation,
) {
    let width = fb.width();
    let height = fb.height();

    let top_margin = classic_top(fb.width());
    let bottom_margin = 10u32;
    let area_top = top_margin;
    let area_height = height.saturating_sub(top_margin + bottom_margin);

    let Palette {
        border,
        panel_bg,
        label_color,
        value_color,
        ..
    } = palette;
    let border_thickness = 2u32;

    struct Panel {
        label: &'static str,
        value: String,
        detail: String,
    }

    let Readings {
        gpu_percent,
        gpu: gpu_data,
        cpu_temp,
        cpu_power,
        cpu_mhz,
        ..
    } = *data;
    let fps_value = gpu_data
        .fps
        .map_or_else(|| "--".to_string(), |f| f.to_string());
    let fps_detail = if gpu_data.fps.is_some() {
        "FULLSCREEN".to_string()
    } else {
        "--".to_string()
    };

    let gpu_value = gpu_percent.map_or_else(|| "N/A".to_string(), |p| format!("{p:.0}%"));
    let gpu_detail = {
        let mut parts: Vec<String> = Vec::new();
        if cfg!(windows) {
            parts.push("AMD".into());
        }
        if let Some(t) = gpu_data.temperature_c {
            parts.push(format!("{t}C"));
        }
        if let Some(w) = gpu_data.power_w {
            parts.push(format!("{w}W"));
        }
        if let Some(r) = gpu_data.fan_rpm {
            parts.push(format!("{r}rpm"));
        }
        if parts.is_empty() {
            "N/A".to_string()
        } else {
            parts.join(" ")
        }
    };

    let cpu_pct = data.cpu_percent;
    let cpu_value = format!("{cpu_pct:.0}%");
    let cpu_detail = {
        let mut parts: Vec<String> = Vec::new();
        if let Some(m) = cpu_mhz {
            parts.push(format_freq_mhz(m));
        }
        if let Some(t) = cpu_temp {
            parts.push(format!("{t:.0}C"));
        }
        if let Some(w) = cpu_power {
            parts.push(format!("{w:.0}W"));
        }
        if parts.is_empty() {
            "N/A".to_string()
        } else {
            parts.join(" ")
        }
    };

    let used_mb = data.used_bytes / 1024 / 1024;
    let total_mb = data.total_bytes / 1024 / 1024;
    let ram_pct = if total_mb > 0 {
        (used_mb as f32 / total_mb as f32) * 100.0
    } else {
        0.0
    };
    let ram_value = format!("{ram_pct:.0}%");
    let ram_detail = format!("{used_mb}/{total_mb}MB");

    let panels = [
        Panel {
            label: "FPS",
            value: fps_value,
            detail: fps_detail,
        },
        Panel {
            label: if cfg!(windows) { "3D ALL" } else { "GPU" },
            value: gpu_value,
            detail: gpu_detail,
        },
        Panel {
            label: "CPU",
            value: cpu_value,
            detail: cpu_detail,
        },
        Panel {
            label: "RAM",
            value: ram_value,
            detail: ram_detail,
        },
    ];

    let stacked = is_portrait(rotation) || width == height;
    let gap = (width.min(height) / 30).clamp(3, 14);
    let area = dashboard::Rect {
        x: 0,
        y: area_top,
        w: width,
        h: area_height,
    };
    for (i, panel) in panels.iter().enumerate() {
        let tile = if stacked {
            area.row(i as u32, 4)
        } else {
            area.col(i as u32, 4)
        };
        let r = tile.inset(gap / 2, gap / 2);
        fb.fill_rect(r.x, r.y, r.w, r.h, border.0, border.1, border.2);
        let inner = r.inset(border_thickness, border_thickness);
        fb.fill_rect(
            inner.x, inner.y, inner.w, inner.h, panel_bg.0, panel_bg.1, panel_bg.2,
        );
        let body = inner.inset(3, 3);
        let small = (body.h / 40).clamp(1, 4);
        let band = Framebuffer::text_height(small) + 2;
        let lines = [
            (panel.label, body.y, band, small, label_color),
            (
                &panel.value,
                body.y + band,
                body.h.saturating_sub(2 * band),
                18,
                value_color,
            ),
            (
                &panel.detail,
                body.y + body.h.saturating_sub(band),
                band,
                small,
                label_color,
            ),
        ];
        for (text, y, h, cap, color) in lines {
            let scale = fit_text_scale(text, body.w, cap.min(h / 7));
            let (w, th) = (
                Framebuffer::text_width(text, scale),
                Framebuffer::text_height(scale),
            );
            if w <= body.w && th <= h {
                fb.draw_text(
                    body.x + (body.w - w) / 2,
                    y + (h - th) / 2,
                    text,
                    color.0,
                    color.1,
                    color.2,
                    scale,
                );
            }
        }
    }
}

/// Warna teks yang aman dibaca di atas background.
///
/// Tanpa background, warna accent dipakai apa adanya. Dengan background, kontras
/// accent diuji terhadap luminansi area teks; kalau tidak cukup (mis. teks putih
/// di atas foto terang), diganti hitam atau putih mana yang lebih kontras.
fn readable(
    bg: Option<&background::Background>,
    accent: (u8, u8, u8),
    rotation: Rotation,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> (u8, u8, u8) {
    match bg {
        Some(b) => b.text_color_for(accent, x, y, w, h, is_portrait(rotation)),
        None => accent,
    }
}

pub(super) fn clock_scales(width: u32, height: u32, time: &str, date: &str) -> (u32, u32, u32) {
    let gap = (height / 10).clamp(4, 20);
    let lines = height.saturating_sub(gap) / Framebuffer::text_height(1);
    let avail = width.saturating_sub(16);
    let date_scale = fit_text_scale(date, avail, (lines / 4).min(6));
    let time_scale = fit_text_scale(time, avail, lines.saturating_sub(date_scale).min(20));
    (time_scale, date_scale, gap)
}

/// Gambar jam digital besar di tengah area yang biasanya dipakai bar EQ,
/// dipanggil sebagai pengganti `draw_bars` saat lagi diam/idle (bar EQ kosong
/// nggak ada gunanya digambar terus). Baris info kecil (`draw_status_lines`)
/// tetap digambar terpisah seperti biasa, tidak terpengaruh fungsi ini.
pub(super) fn draw_idle_clock(
    now: chrono::DateTime<Local>,
    fb: &mut Framebuffer,
    accent: (u8, u8, u8),
    rotation: Rotation,
    date_marquee: &mut Marquee,
    bg: Option<&background::Background>,
) {
    let width = fb.width();
    let height = fb.height();

    let (r, g, b) = accent;

    let area_top = classic_top(width);
    let area_height = height.saturating_sub(area_top + 10);
    let time_str = now.format("%H:%M:%S").to_string();
    let date_str = now.format("%A, %d %B %Y").to_string();
    let (time_scale, date_scale, gap) = clock_scales(width, area_height, &time_str, &date_str);

    let time_width = Framebuffer::text_width(&time_str, time_scale);
    let time_height = Framebuffer::text_height(time_scale);

    let date_width = Framebuffer::text_width(&date_str, date_scale);
    let date_height = Framebuffer::text_height(date_scale);

    let block_height = time_height + gap + date_height;
    let block_top = area_top + area_height.saturating_sub(block_height) / 2;

    let time_x = width.saturating_sub(time_width) / 2;
    let (tr, tg, tb) = readable(
        bg,
        (r, g, b),
        rotation,
        time_x,
        block_top,
        time_width,
        time_height,
    );
    fb.draw_text(time_x, block_top, &time_str, tr, tg, tb, time_scale);

    let date_y = block_top + time_height + gap;
    let clip_left = 8u32;
    let clip_right = width.saturating_sub(8);
    let date_area = clip_right.saturating_sub(clip_left);
    if date_area > 0 {
        if date_marquee.tick(&date_str, date_area, date_scale) {
            let loop_text = format!("{date_str}{MARQUEE_GAP}");
            let loop_width = Framebuffer::text_width(&loop_text, date_scale) as i64;
            let base_x = clip_left as i64 - date_marquee.offset_px as i64;
            let (dr, dg, db) = readable(
                bg,
                (r, g, b),
                rotation,
                clip_left,
                date_y,
                date_area,
                date_height,
            );
            fb.draw_text_clipped(
                base_x, date_y, &loop_text, dr, dg, db, date_scale, clip_left, clip_right,
            );
            fb.draw_text_clipped(
                base_x + loop_width,
                date_y,
                &loop_text,
                dr,
                dg,
                db,
                date_scale,
                clip_left,
                clip_right,
            );
        } else {
            let date_x = clip_left + date_area.saturating_sub(date_width) / 2;
            let (dr, dg, db) = readable(
                bg,
                (r, g, b),
                rotation,
                date_x,
                date_y,
                date_width,
                date_height,
            );
            fb.draw_text(date_x, date_y, &date_str, dr, dg, db, date_scale);
        }
    }
}

/// Gambar 3 baris info di atas layar:
/// - Baris 1: CPU usage + frekuensi real-time + suhu/power, GPU usage,
///   uptime, jam, tanggal.
/// - Baris 2: RAM, network throughput (KB/s) & disk IO (MB/s).
/// - Baris 3: volume master & judul lagu/media yang sedang diputar.
///
/// Field yang datanya tidak tersedia (mis. GPU usage gagal diinisialisasi,
/// atau tidak ada lagu yang diputar) ditampilkan sebagai "N/A" / "-",
/// bukan dihilangkan, supaya posisi baris tetap konsisten.
pub(super) fn draw_status_lines(
    fb: &mut Framebuffer,
    data: &Readings,
    now: chrono::DateTime<Local>,
    bg: Option<&background::Background>,
    now_playing: Option<&str>,
    marquee: &mut Marquee,
    rotation: Rotation,
) {
    let color = (0xE0, 0xE0, 0xE0);

    let Readings {
        gpu_percent,
        gpu: gpu_data,
        cpu_temp,
        cpu_power,
        cpu_mhz,
        volume,
        ..
    } = *data;
    let cpu = data.cpu_percent;
    let used_mb = data.used_bytes / 1024 / 1024;
    let total_mb = data.total_bytes / 1024 / 1024;
    let uptime_str = format_uptime(data.uptime_secs);

    let time_str = now.format("%H:%M:%S").to_string();
    let date_str = now.format("%Y-%m-%d").to_string();

    let gpu_str = match gpu_percent {
        Some(p) => format!("{p:.0}%"),
        None => "N/A".to_string(),
    };
    let gpu_hw_str = {
        let mut parts: Vec<String> = Vec::new();
        if let Some(t) = gpu_data.temperature_c {
            parts.push(format!("{t}C"));
        }
        if let Some(w) = gpu_data.power_w {
            parts.push(format!("{w}W"));
        }
        if let Some(r) = gpu_data.fan_rpm {
            parts.push(format!("{r}rpm"));
        }
        if let Some(f) = gpu_data.fps {
            parts.push(format!("{f}fps"));
        }
        parts.join(" ")
    };
    let gpu_full = if gpu_hw_str.is_empty() {
        gpu_str
    } else {
        if cfg!(windows) {
            format!("3D ALL {gpu_str} AMD {gpu_hw_str}")
        } else {
            format!("{gpu_str} {gpu_hw_str}")
        }
    };

    let cpu_hw_str = match (cpu_temp, cpu_power) {
        (Some(t), Some(w)) => format!("{t:.0}C {w:.0}W"),
        (Some(t), None) => format!("{t:.0}C"),
        (None, Some(w)) => format!("{w:.0}W"),
        (None, None) => "N/A".to_string(),
    };
    let cpu_freq_str = match cpu_mhz {
        Some(m) => format_freq_mhz(m),
        None => "N/A".to_string(),
    };

    let (net_down, net_up) = (data.net.down_kib, data.net.up_kib);
    let (disk_read, disk_write) = data
        .disk
        .map(|d| (format!("{:.1}", d.read_mib), format!("{:.1}", d.write_mib)))
        .unwrap_or_else(|| ("--".into(), "--".into()));
    let volume_str = match volume {
        Some((_, true)) => "MUTE".to_string(),
        Some((pct, false)) => format!("{pct:.0}%"),
        None => "N/A".to_string(),
    };
    let song_str = now_playing.unwrap_or("-");

    if fb.width() < 600 {
        let scale = if fb.width() < 320 { 1 } else { 2 };
        let line_height = Framebuffer::text_height(scale) + 4;
        let margin = if fb.width() < 320 { 2 } else { 8 };

        // Warna per baris: kontras diuji terhadap background di area baris itu,
        // jadi teks putih otomatis jadi hitam di atas foto terang.
        let line_w = fb.width().saturating_sub(margin * 2);
        let mut y = margin;
        let mut lines = [
            format!("CPU {cpu:.0}% {cpu_freq_str} {cpu_hw_str}"),
            format!("GPU {gpu_full}"),
            format!("MEM {used_mb}/{total_mb}MB UP {uptime_str}"),
            format!("NET {net_down:.0}/{net_up:.0}KIB/S D {disk_read}/{disk_write}MIB/S"),
            format!("VOL {volume_str} {time_str} {date_str}"),
        ];
        if line_w < 200 {
            lines[1] = format!("GPU {gpu_full}")
                .split_whitespace()
                .take(5)
                .collect::<Vec<_>>()
                .join(" ");
            lines[2] = format!("MEM {used_mb}/{total_mb}M {uptime_str}");
            lines[3] = format!("N {net_down:.0}/{net_up:.0}K D {disk_read}/{disk_write}M");
            lines[4] = format!("V {volume_str} {time_str} {date_str}");
        }
        for text in lines {
            let scale = fit_text_scale(&text, line_w, scale);
            let (r, g, b) = readable(
                bg,
                color,
                rotation,
                margin,
                y,
                line_w,
                Framebuffer::text_height(scale),
            );
            fb.draw_text_clipped(
                margin as i64,
                y,
                &text,
                r,
                g,
                b,
                scale,
                margin,
                margin + line_w,
            );
            y += line_height;
        }
        let title_x0 = margin;
        let title_x1 = fb.width().saturating_sub(margin);
        let available_width = title_x1.saturating_sub(title_x0);
        let (npx, npy, npz) = readable(
            bg,
            color,
            rotation,
            title_x0,
            y,
            available_width,
            Framebuffer::text_height(scale),
        );
        if available_width > 0 {
            if marquee.tick(song_str, available_width, scale) {
                let loop_text = format!("{song_str}{MARQUEE_GAP}");
                let loop_width = Framebuffer::text_width(&loop_text, scale) as i64;
                let base_x = title_x0 as i64 - marquee.offset_px as i64;
                fb.draw_text_clipped(
                    base_x, y, &loop_text, npx, npy, npz, scale, title_x0, title_x1,
                );
                fb.draw_text_clipped(
                    base_x + loop_width,
                    y,
                    &loop_text,
                    npx,
                    npy,
                    npz,
                    scale,
                    title_x0,
                    title_x1,
                );
            } else {
                fb.draw_text(title_x0, y, song_str, npx, npy, npz, scale);
            }
        }
    } else {
        let scale = (fb.width() / 700).clamp(1, STATUS_TEXT_SCALE);
        let line_height = Framebuffer::text_height(scale) + 6;

        let line1 = format!(
            "CPU {cpu:.0}% {cpu_freq_str} {cpu_hw_str}  GPU {gpu_full}  UP {uptime_str}  {time_str}  {date_str}"
        );

        let line2 = format!(
            "MEM {used_mb}/{total_mb}MB  NET DN {net_down:.0}KIB/S UP {net_up:.0}KIB/S  DISK R {disk_read}MIB/S W {disk_write}MIB/S"
        );

        let line3_prefix = format!("VOL {volume_str}  NOW PLAYING: ");
        let status_w = fb.width().saturating_sub(40);
        let mut y = 8u32;
        let (r1, g1, b1) = readable(
            bg,
            color,
            rotation,
            20,
            y,
            status_w,
            Framebuffer::text_height(scale),
        );
        fb.draw_text(20, y, &line1, r1, g1, b1, scale);
        y += line_height;
        let (r2, g2, b2) = readable(
            bg,
            color,
            rotation,
            20,
            y,
            status_w,
            Framebuffer::text_height(scale),
        );
        fb.draw_text(20, y, &line2, r2, g2, b2, scale);
        y += line_height;

        let (r3, g3, b3) = readable(
            bg,
            color,
            rotation,
            20,
            y,
            status_w,
            Framebuffer::text_height(scale),
        );
        let prefix_width = fb.draw_text(20, y, &line3_prefix, r3, g3, b3, scale);
        let title_x0 = 20 + prefix_width;
        let title_x1 = fb.width().saturating_sub(20);
        let (npx, npy, npz) = readable(
            bg,
            color,
            rotation,
            title_x0,
            y,
            title_x1.saturating_sub(title_x0),
            Framebuffer::text_height(scale),
        );
        let available_width = title_x1.saturating_sub(title_x0);

        if available_width == 0 {
        } else if marquee.tick(song_str, available_width, scale) {
            let loop_text = format!("{song_str}{MARQUEE_GAP}");
            let loop_width = Framebuffer::text_width(&loop_text, scale) as i64;
            let base_x = title_x0 as i64 - marquee.offset_px as i64;
            fb.draw_text_clipped(
                base_x, y, &loop_text, npx, npy, npz, scale, title_x0, title_x1,
            );
            fb.draw_text_clipped(
                base_x + loop_width,
                y,
                &loop_text,
                npx,
                npy,
                npz,
                scale,
                title_x0,
                title_x1,
            );
        } else {
            fb.draw_text(title_x0, y, song_str, npx, npy, npz, scale);
        }
    }
}

#[test]
fn game_values_stay_in_their_panels() {
    let data = Readings {
        cpu_percent: 100.,
        total_bytes: 32 << 30,
        used_bytes: 32 << 30,
        gpu_percent: Some(100.),
        cpu_temp: Some(68.),
        cpu_power: Some(90.),
        cpu_mhz: Some(4200),
        gpu: sensors::Gpu {
            fps: Some(120),
            frequency_mhz: None,
            temperature_c: Some(75),
            power_w: Some(230),
            fan_rpm: Some(2100),
        },
        ..Default::default()
    };
    let dir = std::path::Path::new("target/dashboard-previews");
    std::fs::create_dir_all(dir).unwrap();
    let palette = Palette::new(Theme::Standard, ColorMode::Default);
    for (w, h) in [
        (640, 172),
        (1280, 480),
        (360, 360),
        (1920, 462),
        (1920, 440),
        (1600, 720),
        (854, 480),
        (960, 540),
        (800, 480),
        (960, 320),
    ] {
        for rotation in [Rotation::Deg0, Rotation::Deg90] {
            let size = rotation.canvas(Resolution::new(w, h));
            let (w, h) = (size.width, size.height);
            let mut fb = Framebuffer::new(size);
            draw_game_dashboard(&mut fb, &data, palette, rotation);
            let mut with_status = fb.clone();
            draw_status_lines(
                &mut with_status,
                &data,
                Local::now(),
                None,
                Some("Game"),
                &mut Marquee::new(),
                rotation,
            );
            let top = classic_top(w);
            let start = (top * w * 3) as usize;
            assert!(
                with_status.as_bytes()[start..] == fb.as_bytes()[start..],
                "header overflow {w}x{h}"
            );
            let area = dashboard::Rect {
                x: 0,
                y: top,
                w,
                h: h - top - 10,
            };
            for i in 0..4 {
                let tile = if is_portrait(rotation) || w == h {
                    area.row(i, 4)
                } else {
                    area.col(i, 4)
                };
                let mut count = 0;
                for y in tile.y..tile.y + tile.h {
                    for x in tile.x..tile.x + tile.w {
                        let offset = ((y * w + x) * 3) as usize;
                        if fb.as_bytes()[offset..offset + 3] == [240, 240, 240] {
                            count += 1;
                            assert!(
                                x > tile.x + 2
                                    && y > tile.y + 2
                                    && x + 2 < tile.x + tile.w
                                    && y + 2 < tile.y + tile.h
                            );
                        }
                    }
                }
                assert!(count > 0, "missing value {i} on {w}x{h}");
            }
            if matches!((w, h), (640, 172) | (1280, 480) | (360, 360) | (172, 640)) {
                std::fs::write(
                    dir.join(format!("classic-{w}x{h}.png")),
                    png_save::encode(&with_status),
                )
                .unwrap();
            }
        }
    }
}
