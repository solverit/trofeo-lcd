# Guide: Using the Trofeo LCD as a Second Monitor

**English** · [Bahasa Indonesia](./GUIDE_SECOND_MONITOR.id.md)

This guide explains how to turn the **Thermalright Trofeo LCD**
into a **real second monitor on Windows**, so you can drag app windows (like
Spotify, Discord, a browser, or Task Manager) directly onto the Trofeo
screen.

---

## 1. How it works

The Trofeo screen connects to the PC only through a USB cable (no HDMI /
DisplayPort). Therefore:

1. We create a **Virtual Monitor** in Windows at the native resolution
   **1280×480** for the 6-inch LCD (1920×462 for the 9.16-inch model).
2. The **`trofeo_screen`** program captures that virtual monitor in real
   time via the GPU (DXGI Desktop Duplication API) and sends it to the Trofeo
   screen over USB.

---

## 2. Step 1: Installing the Virtual Display Driver (VDD)

1. Visit the open-source **[Virtual-Display-Driver (VDD)](https://github.com/itsmebias/virtual-display-driver/releases)** releases page.
2. Download the latest `.zip` and extract it (e.g. to `C:\VirtualDisplayDriver`).
3. Open the config file `vdd.xml` (or `options.txt`, depending on the VDD
   version) with Notepad.
4. Add the special Trofeo Vision resolution:
   ```xml
   <resolution>
     <width>1280</width>
     <height>480</height>
     <refresh_rate>60</refresh_rate>
   </resolution>
   ```
5. Right-click `install.bat` (or run the VDD install command) as
   Administrator.
6. Open **Windows Settings → System → Display**:
   - A new monitor (**Display 2**) should appear.
   - Set its resolution to **1280 × 480**.
   - Position the second monitor above, below, or beside your main monitor
     as you wish.

---

## 3. Step 2: Running `trofeo_screen`

### Check detected monitors

```bash
cargo run --bin trofeo_screen -- --list-displays
```

Or from the release binary (`.\target\release\trofeo_screen.exe --list-displays`):

```text
Detected Monitors:
---------------------------------------------------------------------------
INDEX  ADAPTER                  DEVICE           RESOLUTION  STATUS
---------------------------------------------------------------------------
0      AMD Radeon RX 6600       \\.\DISPLAY1     1920x1080    Active
1      IddCx Virtual Display    \\.\DISPLAY2     1280x480     Active [LCD]
---------------------------------------------------------------------------
```

Automatic capture requires exactly one active display matching the LCD size.
For 90° or 270°, swap the width and height. If there is no unique match, check
`--list-displays` and select an active output with `--display N`. Verify its index
after changing the monitor setup. If capture loses the original output, the
program stops instead of switching to another desktop.

### Start streaming to the Trofeo screen

```bash
cargo run --release --bin trofeo_screen
```

Or just run the compiled binary:

```powershell
.\target\release\trofeo_screen.exe
```

The program will automatically:

1. Connect to the Trofeo screen over USB HID (`0416:5302`) / LY (`0416:5408`, `0416:5409`).
2. Capture the virtual monitor in real time.
3. Stream window movement and the mouse cursor to the Trofeo screen.

---

## 4. Options & command-line arguments

| Option | Purpose | Default |
|---|---|---|
| `-l`, `--list-displays` | List detected monitors and exit | - |
| `-d`, `--display <N>` | Pick a monitor index manually when there are several | Auto (LCD resolution) |
| `--fps <N>` | Maximum target frame rate while the screen moves | `30` |
| `--idle-fps <N>` | Polling speed while the screen is static (saves CPU) | `10` |
| `-q`, `--quality <1-100>` | Target JPEG quality, reduced when necessary to fit the firmware limit | `75` |
| `-r`, `--rotate [DEG]` | Rotate 0°, 90°, 180° or 270°. The flag alone selects 180° | `0` |
| `--hide-console` | Hide the console window (nice for startup) | `false` |
| `-k`, `--screenshot-key <KEY>` | Global hotkey to save a screenshot of the logical canvas before panel rotation (f1-f12, `printscreen`). Lossless PNG files (deflate-compressed — pixel-perfect but small) are saved to your **Desktop** | off |

### Example use cases

* **If the screen is mounted upside down**:
  ```powershell
  .\target\release\trofeo_screen.exe --rotate
  ```
* **Sharper images (e.g. for small text)**:
  ```powershell
  .\target\release\trofeo_screen.exe --quality 85 --fps 25
  ```
* **Auto-start at Windows login with no black window**:
  ```powershell
  .\target\release\trofeo_screen.exe --hide-console
  ```

---

## 5. Auto-start at Windows boot / login

1. Press `Win + R`, type `shell:startup`, and press **Enter**.
2. Right-click inside that folder → **New** → **Shortcut**.
3. Point the target at the executable location:
   ```text
   "C:\Users\USER\Documents\Default Project\trofeo-lcd\target\release\trofeo_screen.exe" --hide-console
   ```
4. Click **Next** and name it `Trofeo Screen`. The second monitor will now
   activate automatically every time you log into Windows!

---

> ⚠️ **Important:** `trofeo_screen` and `trofeo_lcd` use the same LCD — run
> **one of them**, never both at the same time.
