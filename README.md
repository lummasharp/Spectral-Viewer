# Spectral Viewer v0.5.0

A small, native desktop image viewer written in Rust. It focuses on opening local images quickly and browsing a folder without editing tools.

![Spectral Viewer's UI](https://github.com/lummasharp/Spectral-Viewer/blob/main/docs/assets/ui.png)

## Features

- Open images from your file manager's "Open with" menu, by drag and drop, or from the app
- Browse supported images in the same folder
- Smooth cursor-centered mouse-wheel zoom and click-drag panning
- Switchable smooth and nearest-neighbor image scaling
- Fit-to-window and 100% views
- Rotate and horizontal/vertical flip without modifying the file.
- Animated GIF and WebP playback
- Copy to clipboard, show in the file manager (Explorer, Finder, Dolphin, Nautilus, ...), and move to the Trash / Recycle Bin
- Toolbar scales down to fit narrow windows
- Fullscreen mode
- Fullscreen hides the on-screen controls for distraction-free viewing
- Double-click the displayed image to enter or leave fullscreen
- Escape key exits fullscreen mode
- EXIF orientation handling
- Clear file name, folder position, zoom level, image metadata, and load errors
- Background image decoding, adjacent-image preloading, and a bounded image cache
- Automatic GitHub release checks (one-click background installation on Windows)
- Runs on Linux (X11 and Wayland, first-class on CachyOS and Arch), Windows, and macOS

Supported by default: AVIF, BMP, DDS, OpenEXR, GIF, HDR, ICO, JPEG, PNG/PNM, QOI, SVG, TGA, TIFF, and WebP.

## Install on Linux

### CachyOS / Arch Linux

```sh
sudo pacman -S --needed base-devel git
git clone https://github.com/lummasharp/Spectral-Viewer.git
cd Spectral-Viewer/packaging/arch
makepkg -si
```

This builds the `spectral-viewer-git` package with your system's `makepkg.conf`, so on CachyOS
it is compiled for the same CPU level (x86-64-v3/v4) as the rest of your repositories. It
installs the app, its menu entry, icons, and AppStream metadata, and registers it as an
**Open with** choice for images. Updates come through `makepkg` / your AUR helper, so the
in-app update check stays off for packaged installs.

The Open dialog uses `kdialog` on KDE Plasma (CachyOS's default) or `zenity` elsewhere.

### Other distributions

Install Rust, CMake, and Yasm (for example `sudo apt install cargo cmake yasm libxkbcommon-dev
libwayland-dev` on Debian/Ubuntu, or `sudo dnf install cargo cmake yasm libxkbcommon-devel
wayland-devel` on Fedora), then:

```sh
make
sudo make install                  # into /usr/local
# or, without root:
make install PREFIX=$HOME/.local
```

Remove it again with `make uninstall` (with the same `PREFIX`).

Set `SPECTRAL_VIEWER_NO_UPDATE_CHECK=1` to turn off the GitHub release check.

## Build and run

Install the current stable Rust toolchain from <https://rustup.rs/>, then:

```sh
cargo run --release
```

Open a specific image:

```sh
cargo run --release -- path/to/image.png
```

Build a standalone optimized executable:

```sh
cargo build --release
```

The executable is written to `target/release/spectral-viewer` (`spectral-viewer.exe` on Windows).

## Build the Windows installer

Install [Inno Setup 6](https://jrsoftware.org/isinfo.php), then run:

```powershell
.\scripts\build-installer.ps1
```

The installer is written to `dist\SpectralViewer-Setup-0.5.0.exe`. It installs per user without requiring administrator access. Spectral Viewer is registered as an available **Open with** and Default Apps candidate for supported image types without changing the user's defaults. During installation, users can optionally add a separate **Open with Spectral Viewer** context-menu command. The final installer page includes a checkbox to launch Spectral Viewer.

The Windows application and installer icon is sourced from `assets\icon.ico`.

Verify the install, context-menu task, and uninstall behavior:

```powershell
.\scripts\test-installer.ps1
```

## Controls

| Action | Control |
| --- | --- |
| Open image | `Ctrl+O` |
| Previous / next | `Left` / `Right`, `Page Up` / `Page Down`, or mouse back / forward |
| First / last | `Home` / `End` |
| Zoom | Mouse wheel or `+` / `-` |
| Pan | Click and drag |
| Fit to window | `F` |
| Actual size | `Ctrl+0` |
| Rotate clockwise / counter-clockwise | `R` / `Shift+R` |
| Flip horizontally / vertically | `H` / `V` |
| Toggle smooth / nearest-neighbor scaling | `S` |
| Copy image to clipboard | `Ctrl+C` |
| Show in file manager | `E` |
| Move to Trash / Recycle Bin | `Delete` |
| Toggle fullscreen | `F11` or double-click the image |
| Exit fullscreen | `Esc` |

## Test

```sh
cargo test
```

Building AVIF support from source requires CMake and an assembler: Yasm, or NASM 2.x (the bundled libaom rejects NASM 3, which CachyOS and Arch ship). Windows also needs Perl. Network loading and editing are intentionally outside the default build.
