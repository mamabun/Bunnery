# Bunnery

Bunnery is a fast photo and video gallery for Windows. It indexes your pictures folders, shows local and cloud-synced files together, and gives you a timeline, albums, favorites, map view, ratings, editing tools and duplicate grouping.

It is written in Rust with `eframe`/`egui`.

## Features

- Timeline gallery with Square, River and Fill layouts, zoom, search and filters.
- Local folders, plus OneDrive, iCloud, Dropbox and Google Drive folders on your PC.
- Albums, favorites, videos, map view and EXIF details.
- Ratings, image editing, RAW development and export.
- Exact duplicate grouping for matching cloud and local files.
- iCloud Photos favorites, locations, thumbnails and content hashes read from iCloud's local database in read-only mode.
- Custom Windows installer with file associations and an uninstaller.

## Requirements

- Windows 10 or 11.
- A recent stable Rust toolchain with Cargo.
- For the installer: the `installrs` command from `third_party/installrs`.

## Build and run

```powershell
cargo run --release
```

To build the release executable:

```powershell
cargo build --release
```

The executable is `target\release\bunnery.exe`.

## Tests

```powershell
cargo test
```

Live tests that read the real iCloud database, Windows Search index or files in `BUNNERY_TEST_PICTURES` are marked `#[ignore]`. Run them only when you want to test against your PC:

```powershell
cargo test -- --ignored
```

## Build the installer

Build the app first, then copy it into the installer input folder:

```powershell
cargo build --release
New-Item -ItemType Directory -Force installer\app | Out-Null
Copy-Item target\release\bunnery.exe installer\app\bunnery.exe -Force
```

Install `installrs` once if it is not on your PATH:

```powershell
cargo install --path third_party/installrs
```

Build the setup executable:

```powershell
installrs build installer --output installer/Bunnery-Setup.exe
```

Run `installer\Bunnery-Setup.exe` to install the app. The installer needs administrator rights. The build copies and setup files are ignored by Git.

## App data

Bunnery keeps its data in `%LOCALAPPDATA%\Bunnery`:

- `index.db` - photo and video index, ratings and settings
- `thumbnails.db` - thumbnail cache
- `icloud_cache.bin` - cached iCloud metadata
- `bunnery.log` - log file
- `locations.db` - cached GPS locations

Bunnery does not modify your photo files or iCloud's database.

## Project layout

- `src/` - Rust application source
- `assets/` - application icon
- `installer/` - Windows installer project
- `third_party/installrs/` - installer builder (MIT license)
- `third_party/wgpu-hal/` - patched graphics crate for Intel Vulkan stability (MIT/Apache-2.0)

## License

Bunnery is released under the WTFPL. See [LICENSE.md](LICENSE.md).

Third-party components in `third_party/` keep their own licenses. See their license files for details.
