<div align="center">
  <img src="./assets/app-icon.png" alt="SuiSuiView app icon" width="96" height="96">
  <h1>SuiSuiView — Image &amp; Comic Viewer for Windows</h1>
  <p><strong>Read local images and comics with the picture and controls you prefer.</strong></p>
  <p>
    <img alt="Rust" src="https://img.shields.io/badge/Rust-000000?logo=rust&logoColor=white">
    <img alt="egui" src="https://img.shields.io/badge/egui-native%20UI-4B5563">
    <img alt="wgpu" src="https://img.shields.io/badge/wgpu-ready-2563EB">
    <a href="https://github.com/BK927/SuiSuiView/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/BK927/SuiSuiView"></a>
    <img alt="License" src="https://img.shields.io/badge/license-GPL--3.0--only-blue">
  </p>
</div>

Image and comic viewer for Windows with Anime4K and other GPU upscalers,
customizable controls, smart two-page reading, and ZIP/CBZ, 7Z/CB7 and RAR/CBR
support.
Open image folders and read in single-page, two-page or continuous vertical view.

**한국어:** 화질부터 조작까지, 내 취향대로 보는 Windows 이미지·만화 뷰어.
SuiSuiView는 폴더·ZIP·CBZ·7Z·CB7·RAR·CBR을 열어 한 페이지·두 페이지·세로 연속 보기로 읽고,
Anime4K·CuNNy·ACNet 등의 확대 방식과 단축키·마우스 동작을 고를 수 있습니다.
GPU 가속과 추천 업스케일러(CuNNy 4x12)는 기본으로 켜져 있으며, GPU 업스케일링은
화면 맞춤 모드에서 사용합니다. 앱 UI는 영어·한국어를 지원합니다.

**Explore SuiSuiView:** [English](https://bk927.github.io/SuiSuiView/) ·
[한국어](https://bk927.github.io/SuiSuiView/ko/) ·
[日本語](https://bk927.github.io/SuiSuiView/ja/) ·
[简体中文](https://bk927.github.io/SuiSuiView/zh-hans/)

## Availability

**[Download the free Windows x64 build](https://github.com/BK927/SuiSuiView/releases/latest)**
as a portable ZIP or a per-user MSI installer (Windows 10/11, no administrator
access). You can also [build from source](#build-from-source) and
[report feedback on GitHub](https://github.com/BK927/SuiSuiView/issues).

The downloads are not code-signed, so Windows SmartScreen may warn on first
launch. Compare the file's SHA-256 (`Get-FileHash <file>` in PowerShell) with
`SHA256SUMS.txt` on the release page before choosing **More info > Run anyway**.
GitHub downloads are updated manually: there is no automatic updater.

If Smart App Control is on (Windows Security > App & browser control), Windows
may block SuiSuiView completely because it is not signed yet, and there is no
Run anyway option. The same file can start one day and be blocked the next.

A paid Microsoft Store edition with the same core viewer is planned; it is
intended to offer installation convenience and support continued development.
Its release date and price have not been announced. The free edition is not a
trial or a feature-limited viewer.

**한국어:** [GitHub Releases](https://github.com/BK927/SuiSuiView/releases/latest)에서
Windows x64용 무료 실행 파일(포터블 ZIP, 관리자 권한이 필요 없는 사용자별 MSI 설치 파일)을
받을 수 있습니다. 코드 서명이 없어서 처음 실행할 때 SmartScreen 경고가 뜰 수 있으니,
릴리즈 페이지의 `SHA256SUMS.txt`와 파일의 SHA-256을 비교한 뒤 실행해 주세요.
스마트 앱 컨트롤이 켜진 PC에서는 서명이 없는 앱이 아예 차단되어 실행되지 않을 수 있고,
이때는 ‘실행’을 선택하는 단추도 나타나지 않습니다.
같은 핵심 뷰어를 담은 유료 Microsoft Store판은 준비 중입니다.

![SuiSuiView showing an original sample in two-page reading mode](./assets/site/reading-spread.png)

The reading samples were made for this project and opened in the actual app.

## Why SuiSuiView?

| Focus | What it means |
| --- | --- |
| Choose the enlargement | Use Anime4K v3.2 CNN x2 S/M (or M after Anime4K's restore step, for anime art damaged by compression), CuNNy or ACNet variants for fit-mode display enlargement with GPU acceleration. CPU upscale filters are also selectable. |
| Make the controls yours | Set keyboard and mouse bindings, choose top-bar scaler quick picks, and adjust scrolling and page-turn behavior. |
| Read local files | Open image folders, `.zip`, `.cbz`, `.7z`, `.cb7`, `.rar` and `.cbr` without unpacking them yourself; switch between single-page, two-page and vertical reading. |
| Keep your place | Reading progress and manual bookmarks use the contents of a ZIP/CBZ, 7Z/CB7 or RAR/CBR as its identity, so renaming or moving the same archive keeps them. |

GPU acceleration (WGPU) is on by default; turning it off selects the
low-memory OpenGL renderer, and switching requires an app restart. GPU
upscaling applies to fit-page, fit-width and fit-height enlargement, not every
manual zoom level. Results and processing cost depend on the image, settings
and hardware. ArtCNN options are experimental. Upscaling changes the displayed
image; it does not overwrite the original or export enlarged files.

The movable **Adjustments / 보정** window provides gamma, brightness, contrast,
black and white points, filter strength, inversion, and advanced quality controls.
Corrections are saved globally across books and restarts; rotation and flips reset
when changing books. Hold the bypass button to inspect the uncorrected image.
The source files are never changed.

## Build From Source

On Windows, install:

1. [Git for Windows](https://git-scm.com/downloads/win).
2. [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
   with **Desktop development with C++**, including the MSVC C++ build tools and
   a Windows SDK. The default build compiles bundled native libraries as well as
   Rust code.
3. [Rust through rustup](https://www.rust-lang.org/tools/install) with the
   **MSVC** host. The repository's `rust-toolchain.toml` selects the exact Rust
   version, and rustup downloads it on the first build.

Open a new PowerShell window after installation, then run:

```powershell
git clone https://github.com/BK927/SuiSuiView.git
cd SuiSuiView
cargo run --release --locked
```

The first build downloads dependencies and can take several minutes. If the
linker or C++ tools cannot be found, use the **Developer PowerShell for Visual
Studio** installed with the build tools. The executable is created at
`target/release/suisuiview.exe` and can be opened directly after the build.

The default build includes WebP decoding and opens AVIF through Windows
codecs. The bundled AVIF decoder (`native-avif`) and PDF-compatible
Illustrator previews need additional dependencies and are not enabled by this
command. Use a release build when evaluating responsiveness.

### Windows release candidates

The **Windows release candidate** GitHub Actions workflow builds the default
Windows x64 viewer, runs release-mode regression and decoder/archive checks,
and uploads a portable ZIP, a per-user MSI, a corresponding-source archive
and SHA-256 hashes.
Every push produces a candidate; public releases are published manually from a
candidate whose checks passed. The workflow has read-only repository permissions
and never publishes a release itself.

LZMA ZIP/CBZ is a required test alongside Stored, Deflate and Bzip2. The
pipeline decodes six image formats through both `auto` and `image-crate` in
folders and both archive extensions (18 cases / 108 pages). A failure blocks
packaging. Source tests also cover prefixes, CRC errors, malformed data and
LZMA streams without an end marker.

For the same packaging locally, use PowerShell 7, Python 3.12+, the Rust MSVC
version pinned in `rust-toolchain.toml` (rustup uses it automatically inside the
repository) and the C++ build tools described above. Commit the public source
first:

```powershell
rustup toolchain install
cargo install cargo-about --locked --version 0.9.2 --features cli
python -m pip install Pillow==11.3.0
./scripts/build-windows.ps1
```

Output goes to `dist/`. The production executable is built at
`target/x86_64-pc-windows-msvc/release/suisuiview.exe`. Packaging uses the static
MSVC runtime and rejects unreviewed DLL imports. WebP, Little CMS and archive
libraries are built from source; no downloaded codec DLLs or external model
weights are included. The ZIP carries `suisuiview-archive-worker.exe` (the
RAR reader, which must stay beside `suisuiview.exe`), `LICENSE`,
`THIRD_PARTY_NOTICES.txt`, generated `THIRD_PARTY_LICENSES.txt`, upstream
notice files and build provenance.
The source archive includes the locked dependencies and patched winit source.

Before making a free GitHub Release public, test the exact ZIP and MSI on a Windows
10/11 x64 user PC without development tools: extract as a standard user, launch
offline, open JPEG/PNG/WebP and ZIP/CBZ in paths containing spaces and Korean
characters, turn pages, switch reading modes, save/reopen settings and bookmarks,
and exercise both the default GPU renderer and the low-memory OpenGL renderer
(switch and restart). Check F1
notices and record OS, graphics driver, ZIP hash and results. Hosted CI and a
developer-machine launch do not replace these checks. Publish the matching source
archive and `SHA256SUMS.txt` alongside the binary ZIP. Builds are unsigned, so
Windows may show publisher/reputation warnings; do not disable Windows protection.


Compare starts off and its toolbar button is hidden for new profiles; enable the
button in toolbar settings if needed. Explicit saved visibility is preserved.
Automatic language selection follows the Windows display language (Korean or
English fallback), independently of regional date/number formatting. Manual
Korean/English selection overrides automatic detection.

The free Windows candidate is packaged as both a portable ZIP and a per-user
MSI (no administrator access or automatic updater). The MSI is authored to install
under `%LocalAppData%\Programs\SuiSuiView`, create a Start menu shortcut, and offer
repair, manual upgrades, and removal through Windows installed apps. Settings
and bookmarks are kept when uninstalling. The installer shows its pages in
Korean on Korean Windows (Korean system and user locale) and in English
elsewhere; the application offers Korean, English, and automatic selection.
Opening the MSI again after installing offers Repair or Remove. If SuiSuiView
is open during an update, setup lists it and asks you to close it first.

MSI and portable copies use separate per-user file registrations. Registering
formats makes SuiSuiView available in Open with / Default apps; Windows still
asks you to choose the default application (see File Associations And Default
Apps below). Generic ZIP, 7Z and RAR remain opt-in. Keep a portable folder in a
permanent location after registering it, and unregister that copy before moving
or deleting it.

The Microsoft Store edition is an MSIX package built from the same verified ZIP
(`scripts/build_msix.py`; the Store signs it). Its manifest declares the image,
CBZ, CB7 and CBR file types, so Settings > File associations only shows the
default-app guidance there. It keeps its own settings and bookmarks, and Windows removes them
when the app is uninstalled. On its first start, if the PC already has ZIP or
MSI data, it copies that data once (settings, reading positions, bookmarks and
plugins). The original stays unchanged, and the two are not kept in sync
afterwards.

Installer builds use GNOME msitools/wixl 0.106, verified against its published
SHA-256. The build tools are separate prerequisites and are not installed on
users' PCs. Only first-party installer dialogs are included. CI tests MSI
installation, upgrade, a failed upgrade, repair, and uninstall in a disposable
standard user account; this is not clean Windows 10/11 consumer-PC acceptance.
Maintenance and the failed upgrade run independently.

An MSI upgrade removes the previous version first and then installs the new
one. If the new version fails or you cancel it, SuiSuiView is left
uninstalled; your settings, reading positions and bookmarks stay, and running
the installer again restores the app.

An upgrade keeps the file types you turned on or off in Settings > File
associations. The first upgrade from 1.2.3 or earlier turns the default types
back on once, because those versions did not record what you turned off. Repair
also restores the default types. Uninstalling removes every registration and
runs no code of its own to do so.

Press `F2` / `Ctrl+O` to open an image or archive, or `F` to open a folder.
GPU upscaling is on in the fit modes; choose another upscaler, or none, in the
scale menu. GPU acceleration is on by default; if it is off (for example after a
GPU startup failure), enable it in Settings (`F5`) > Rendering and restart the
app.

## Open And Read

- `F2` or `Ctrl+O`: open a file.
- `F`: open a folder.
- Drag and drop: open a file or folder directly.
- `PgDn`, `Down`, `Right`, or `Space`: next page.
- `PgUp`, `Up`, `Left`, `Backspace`, or `Shift+Space`: previous page.
- `1`, `9`, or `Z`: fit page.
- `8`: fit width.
- `7`: two-page left-to-right.
- `6`: two-page right-to-left.
- `T`: thumbnail overview (see below).
- `P`: start or stop a slideshow (see below).
- `F5`: settings.
- `F1`: app information and third-party open-source notices.

Right-click opens a context menu with common open, bookmark, navigation, view,
copy, delete, and window actions.

In a book with several pages, move the pointer to the bottom of the viewer for a
bar that jumps to any page (Settings > View turns it off). The page number in the
top bar does the same: click it, type a page and press `Enter`, or drag it. In
fullscreen the top bar appears only while the pointer is at the top. The arrows
at the left and right edge turn pages too; in a right-to-left two-page view the
left one goes on, where the next pages lie. At the end
of an archive, a prompt offers the next file; turning the page again does not
open it.

When `[` or `]` opens a neighboring book, the current view mode carries over if
that book does not already have a saved reading position. A new book opened in
any other way keeps the view mode and reading direction in use in that window
(a newly started window begins with single page), and starts at fit width in
vertical view. A neighboring file that cannot be opened is passed
over, with a message that names it.

If a file cannot be opened while no book is open, the reason stays in the
middle of the window until the next open.

`T` (rebindable in Settings > Keyboard, also in the top bar and the right-click
menu) replaces
the viewer with a grid of the current book's page thumbnails. Arrow keys,
`PgUp`/`PgDn` and `Home`/`End` move the selection, `Enter` or a click jumps to
that page, and `Esc` or `T` closes the grid. In a right-to-left two-page view
each row fills from the right. `Tab` or the second tab shows the books in the
same folder, in the order `[` and `]` use, with their covers; opening one works
like `]`.
Thumbnails are decoded in the background at a small size, only for the part
of the grid on screen, and kept in memory only (up to about 64 MB per book);
nothing is written to disk.

`P` starts a slideshow that turns pages like the next-page key, every 5
seconds by default (Settings > Reading > Slideshow, 1 to 600 seconds). Each
page gets the full time from when it appears (in vertical strip mode, each
screen or panel of a tall page), and the slideshow waits while a dialog, menu,
settings or the overview is open. It ends at the last page,
unless the page edge setting for that kind of book moves to the next
folder/file, in which case it continues with the next book. `P` or `Esc`
stops it; while it runs, `Esc` stops the slideshow instead of quitting. The
screen stays on while pages are turning.

## Supported Files

| Tier | Formats |
| --- | --- |
| Built in | Folders, single images, `.zip`, `.cbz`, `.7z`, `.cb7`, `.rar`, `.cbr`, `.jpg`, `.jpeg`, `.jpe`, `.jfif`, `.png`, `.apng`, `.webp`, `.bmp`, `.dib`, `.gif`, `.tif`, `.tiff`, `.tga`, `.pnm`, `.pbm`, `.pgm`, `.ppm`, `.ico`, `.qoi`, `.psd`, `.clip` (Clip Studio Paint preview) |
| Experimental decoders included | `.dds`, `.exr`, `.hdr`, `.rgbe`, `.jxl`, `.svg`, `.svgz`; compatibility varies and HDR display output is not supported |
| Optional builds only | Read-only `.pdf` books with `format-pdf`, and PDF-compatible `.ai` first-page preview with `native-ai`; both need an app-local PDFium library |
| Through Windows codecs | `.heic`, `.heif`, `.hif` (needs "HEIF Image Extensions" and "HEVC Video Extensions" from the Microsoft Store), `.avif` (needs "AV1 Video Extension"; `native-avif` builds decode it themselves), `.jxr`, `.wdp`, `.hdp` (JPEG XR, part of Windows), camera RAW `.dng`, `.cr2`, `.cr3`, `.crw`, `.nef`, `.nrw`, `.orf`, `.rw2`, `.pef`, `.sr2`, `.arw`, `.raf`, `.raw` (needs "Raw Image Extension" from the Microsoft Store) |
| Not currently supported | `.pdf` in default builds, `.bpg` |

Archive formats outside the built-in tiers can be opened through a plugin (see
Plugins below). A plugin may open books or redraw pages; decoding images is never a
plugin's job, so HEIC/HEIF, JPEG XR, camera RAW, AVIF and other image formats
stay with SuiSuiView's built-in decoders and the user's Windows codecs.

Pages follow the names in natural order, one folder after another: `Chapter 1`,
`Chapter 1.5`, `Chapter 2`. Hidden files and folders (a name that starts with a
dot) are left out, unless an archive holds nothing else. ZIP files that do not
say how their names are encoded show readable names when these are UTF-8 or, on
a Korean PC, Korean.

RAR and CBR books (RAR 1.5-4.x and RAR 5) are read by
`suisuiview-archive-worker.exe`, a separate program beside `suisuiview.exe`
that uses libarchive. If a damaged archive crashes or stalls it, only the page
being read fails and the book reads on with a fresh worker. The worker runs at
Windows' Low integrity level: it can read your books but cannot change your
files or registry settings, even if a crafted archive took it over. If Windows
refuses to start it that way, the book does not open and says why. SuiSuiView
cannot create or change RAR archives and contains no UnRAR code. Not supported:
password-protected pages or archives, multi-volume (split) archives, solid
RAR 4 archives, and RAR 5 archives that need a dictionary over 64 MB (RAR 7's
large dictionaries); each reports why. A `.cbz` holding RAR or 7z data and a
`.cbr` holding ZIP data open too. Builds without the default `format-rar`
feature do not open RAR/CBR.

PSD shows a flattened composite preview, not layers or Photoshop effects.
Clip Studio Paint `.clip` files show the flattened preview stored inside the
file, not layers or vector data.
7Z/CB7 archives are read-only; password-protected archives and entries are
not supported (an archive whose file names are readable still opens, and only
its encrypted pages fail). Solid archives decode front to back, so jumping far
back in a large solid archive can take a moment. JPEG XL shows the first frame
of an animation; HDR JPEG XL is tone-mapped to SDR. SVG is drawn at the
display size, with 100% as the size written in the file (at least 256 and at
most 4096 pixels on the longer side), without scripts, animation or external files or links (embedded
images still show); text uses fonts installed on Windows, and documents too
heavy to render quickly or safely show a page error instead.
HEIC/HEIF, AVIF, JPEG XR and camera RAW are decoded by the codecs installed in
Windows (Windows Imaging Component); SuiSuiView bundles none. A page whose
codec is missing names the Store extension, offers a button that opens its
Store page, and can retry after you install it. Without the Raw Image
Extension, camera RAW files still show the JPEG preview stored in the file
when one is found. These pages decode at full size before scaling, so large
RAW files take longer than JPEGs; HDR JPEG XR and HEIC are clipped to SDR.
Optional `.ai` support alone does not add general PDF reading. Some unsupported file
extensions are recognized to explain why they cannot be opened. Animated GIF, APNG
and WebP files play on the page, and playback pauses while the window is in
the background. Animations play whole at display resolution; long or large
ones are decoded as they play, so memory use stays small but they need some
CPU while playing.

## Decoder Settings

Auto Fast selects the app's validated fast paths and falls back when needed.
Compatibility mode keeps the conservative baseline, and Custom mode lets you
override individual formats from Settings.

WebP support, including the native `libwebp` backend, is enabled by default.
AVIF opens through Windows codecs by default; the bundled AVIF decoder
(`native-avif`), PDF books (`format-pdf`) and the PDF-compatible `.ai` preview
backend are optional and off by default. 7Z/CB7 (sevenz-rust2), JPEG XL (jxl-oxide) and SVG (resvg) are pure
Rust, on by default, and can be left out of a build through the `format-7z`,
`format-jxl` and `format-svg` Cargo features. JPEG XL follows the EXIF
orientation and embedded ICC settings; SVG ignores both. The `format-wic`
feature (on by default) reads HEIC/HEIF, JPEG XR and camera RAW through Windows
codecs; they follow the EXIF orientation and embedded ICC settings too.

## Settings

`F5` opens the settings window. Settings, window state, each book's reading
position and page bookmarks are saved in one database file, `suisuiview.db`.

- General: UI language, in-app delete confirmation, ESC exit, always-on-top,
  notifications, remembering recent locations, single instance (off by
  default; when on, files opened from Explorer go to the running window), and
  the external editor for `Ctrl+E`.
- View: viewer chrome (status bar, file name overlay, page arrows, window
  border, pixel grid at high zoom), which top-bar groups are shown and whether
  the top bar stays pinned, and the top-bar scaler quick picks.
- Reading: automatic resume, resume by file identity, whether a different
  archive at the same path continues from the old one, remembering ZIP page names
  (with a button to clear them) and zoom per book; the transition effect,
  first/last-page behavior for images and archives (Ask prompts auto-dismiss
  unless hovered), wheel mode and large-image anchor; the slideshow time per
  page; and vertical scroll amounts and panel snapping.
- Rendering: GPU acceleration (changing it restarts the app; other open windows
  change at their next start), GPU upscaler, CPU upscale filter, linear-light
  downscaling, debanding, opening large images faster, EXIF orientation, and
  embedded ICC conversion.
  Fixed 2x GPU SR upscalers skip tiny enlargements, can auto-stack once for
  large enlargement, and use the selected WGPU downscaler when their 2x/4x
  output is larger than the final display size. Recommended, the default, is
  CuNNy 4x12; None leaves enlargement to the CPU filter (CatmullRom by default).
  Shrinking uses GPU Pyramid Lanczos3. The adjustment window also offers CPU
  Mitchell/Lanczos3 and GPU Pyramid Mitchell/Hamming, with linear-light scaling.
  GPU debanding offers Off/Weak/Medium/Strong and custom strength, radius, grain,
  and iteration controls. The scaler tooltip reports the active path and bypasses.
  Upscalers can be browsed as Recommended, All (grouped by family), or Experimental;
  existing toolbar quick picks remain available.
  Cache cleanup preserves images needed by the current frame and reusable
  quality-processing buffers; nearby texture preparation follows the active
  display path to avoid uploading unused copies.
- Performance: decoder mode (Auto Fast, Compatibility, or Custom, which expands
  per-format decoder and faster-opening choices; JPEG, PNG, WebP, BMP, and
  GIF can follow Open large images faster under Rendering or be enabled/disabled
  individually, and turning that setting off always wins), prefetch and
  progressive previews, and a total memory budget (Saver/Standard/Ample
  presets, an automatic renderer-aware default, or a manual limit) with an
  estimate of cached display-image and GPU texture bytes. This is not total
  process RAM or physical VRAM usage. Image information reports the actual
  decoder and preparation path. It has no color details for HEIC/HEIF, AVIF,
  JPEG XL, JPEG XR, PSD, `.clip`, SVG and camera RAW.
- File associations: on Windows, explains how to make SuiSuiView the default
  app and which of its file types still open with another app, and adds
  SuiSuiView to Open with and Default Apps for selected image and comic file
  types. The section shows what this copy has registered. HEIC/HEIF, JPEG XR
  and camera RAW are listed, and selected by default, only when the Windows
  codec for them is installed; the MSI does not register them by default and
  the Store edition does not declare them.
- Plugins: adds plugins (see Plugins below), lists what each one does, and turns
  them on or off. Details shows whether it is running, the program, the command
  and the permissions it declares. A plugin's own settings
  (for example image quality) are edited here too; a change restarts that
  plugin, and books already open keep reading. Buttons a plugin declares (for
  example Log in) appear under it once it is enabled, with the plugin's reply.
- Keyboard and Mouse: customizable keyboard shortcuts and mouse actions
  (double-click maximize and middle-click fullscreen by default).

**Open large images faster** is on by default. It lets large JPEG, WebP,
PNG, BMP, and GIF pages use format-specific display-sized preparation before
falling back to full decode plus the selected CPU downscale filter. Original-size
PNG row decoding is independent of these display-preparation switches.

The UI language can be set to system default, Korean, or English. UI text and
state words such as Default, Off, and Experimental are localized, while
technical names such as JPEG and ZIP/CBZ stay in English.

## File Associations And Default Apps

SuiSuiView never changes which app opens your files: Windows lets only you
choose default apps. The MSI registers SuiSuiView for the image types, CBZ,
CB7 and CBR so it appears in Open with; a portable copy registers only when you select
Register and open Default Apps in Settings > File associations; the Microsoft
Store edition declares the same types in its manifest.

To make SuiSuiView the default app:

1. Open Settings (`F5`) > File associations and select Open Default Apps.
   Windows Settings opens SuiSuiView's own page under Apps > Default apps (a
   portable copy that is not registered yet gets the general Default apps
   page).
2. Under a file type such as `.jpg`, select the box that shows its current
   app (or Choose a default), pick SuiSuiView, and select Set default. Repeat
   for each type you want; the others keep their current app.
3. A type that page does not list, such as `.cbz` on a PC without another
   comic reader, is set from File Explorer: right-click a file, select Open
   with > Choose another app, pick SuiSuiView, and select Always.

The same section lists the registered types that still open with another app;
Check again refreshes it after you change defaults in Windows. SuiSuiView reads
this without administrator rights and never writes it.

After the MSI installs SuiSuiView, or after you register a portable copy, the
next start shows a small hint in the corner of the window that points to this
section. It never blocks reading, and it is shown only once. The MSI's finish
page also has a Launch SuiSuiView checkbox, on by default, and an Open
Windows Default Apps checkbox, off by default.

## Plugins

A plugin adds a feature with a separate program: an upscaler that redraws pages,
or a source of books from a remote place or a file type SuiSuiView cannot read.

| Plugin | What it does |
| --- | --- |
| [MangaJaNai](https://github.com/BK927/suisuiview-mangajanai) | Restores the screentones and lines of manga. Its models are for non-commercial use only. |

The puzzle piece in the toolbar holds everything plugins offer: their book lists,
the switches of their upscalers, Add plugin and the plugin settings. It can be
hidden under View > Toolbar.

To add one, drop its `plugin.json` or its folder on the window, or use Add plugin
in that menu. One window shows what it is, with the program and exact command
under **Details**; **Add** checks it, adds it and turns it on. Writing one takes
no more than a `plugin.json` if a command-line tool already does the work:
[PLUGINS.md](PLUGINS.md) is the guide for authors.

- Plugins run with your user permissions, so add only what you trust. No program
  starts before you press **Add**, and **Details** shows the exact command.
  Declared permissions are shown but not enforced.
- A plugin that is not used costs nothing. An upscaler is started for a few pages
  and ends with them; a book source starts when a book first needs it and stops
  after a while, when you turn it off or quit. A plugin that keeps crashing is
  turned off for the rest of the session.
- SuiSuiView does not include, download or update plugins or the programs they
  use. Tools and models have their own licenses.
- Plugins are kept in `plugins/<id>/`, next to `suisuiview.db`. Remove in Settings
  moves that folder to the recycle bin; a program you installed yourself stays.

### Upscalers

- The page appears at once, and the tool's picture takes its place when it is
  ready. The pages of the next turn are always prepared in advance, and as many
  after them as the memory setting allows.
- The plugin lists the scales its tool can make, and SuiSuiView asks for the
  smallest one that is large enough for the page. The tool's picture is only
  resized to the window after that; no other upscaler is applied to it.
- Until the picture is ready the page is enlarged plainly (no built-in upscaler
  runs in between), and the toolbar says what comes next. If the plugin stops
  after repeated errors, the built-in upscaler you chose takes over.
- It needs GPU acceleration (WGPU) and works in fit-page, fit-width and
  fit-height views. Manual zoom and original size show the page's own pixels.
- Pages are written to a temporary folder in the app's cache only while the tool
  runs and are deleted right after. Results stay in memory until the book
  closes, or until the next page turn after the upscaler is turned off. Your
  files are never changed.

### Book sources

- They open archive formats SuiSuiView cannot read itself (for example ACE) and
  remote libraries or catalogs. Decoding images is never a plugin's job; it stays
  with SuiSuiView's built-in decoders and the user's Windows codecs. A plugin
  cannot claim image formats or formats SuiSuiView opens itself, such as ZIP/CBZ,
  7Z/CB7, RAR/CBR or JPEG; those extensions are ignored and shown under the
  plugin in Settings.
- A plugin can offer book lists (for example a board or a library). They appear
  by name in the toolbar's plugin menu and in the right-click menu, and fill the
  window with covers, or with rows if you prefer. Books you started show how far
  you read. Click one to open it, or use the arrow keys and Enter; Escape goes
  back to the book you were reading. If the plugin offers a search, `/` or
  `Ctrl+F` goes to it, and Enter searches.
- A plugin can give its list a look of its own: a colour, a front page with a
  banner, a ranking and the books you have begun, a board with columns, or a
  gallery. On a board in a wide window the first click shows an item beside the
  list and the second opens it. Buttons a plugin adds, such as Recommend, are
  also in the right-click menu of an item. "Continue reading" is filled by
  SuiSuiView; the plugin does not learn what you read there.
- While a book from a list is open, a button beside Open returns to the list,
  which is still where you left it.
- More is loaded as you scroll. After three pages in a row with nothing to show,
  loading waits for Load more. Refresh also reloads the filters (for example
  categories that appear after logging in) and keeps the current choices that
  remain. Next/previous book then moves to the neighbouring item when the plugin
  supports it. For plugins marked as showing sensitive content, thumbnails stay
  hidden (and are not even downloaded) until you tick Show thumbnails, for the
  current session.
- `suisuiview-cli --plugin-check <plugin-dir> [--open <source-id> <locator>]
  [--pages <count>] [--catalog <catalog-id>] [--search <text>]` validates a
  plugin folder, runs its handshake, and optionally opens one book or lists the
  first page of a catalog, or of a search in it. It reports page and thumbnail
  sizes and formats only.

## Comparison And Output Quality

Comparison uses the same prepared page, orientation, pan, and physical display
scale as the normal viewer. A and B start from the current corrections and can be
edited independently. Wipe and side-by-side views share navigation. The current
upscaler stays the one that was active when comparison opened; these temporary
values are not saved as presets. The loupe magnifies a cached complete display
result. Moving it does not decode the source or run full SR again, and its size
does not reduce the cost of preparing that result. These model comparisons require WGPU.

**Display first, replace when refined** is optional and off by default. With
Recommended, or with a chosen Anime4K, CuNNy, or ACNet model, it
shows a complete FSR1 EASU+RCAS image using the same debanding and color controls,
then replaces it after the selected model finishes. It resumes GPU batches after
150 ms without input, keeps only the current requests, and replaces a two-page
spread together. If the memory allowance is insufficient it keeps the fast image
and reports the reason. Vertical view on an integrated GPU always works this way,
because enlarging whole pages before showing them froze the window there. It
replaces each page as soon as that page is ready, and the memory allowance does
not stop the pages in view.

On an integrated GPU the single-page view **upscales the next page ahead** while
you read, with the models named above, so a turn neither waits for the upscaler
nor shows a fast image first. One page is kept ready in the reading direction,
within the memory allowance, unless prefetching is off. The first page, a jump
and very quick turns still wait for their page.

Optional **SDR monitor color management** uses the Windows default display-profile
policy. WGPU applies an lcms2-derived LUT after the image, background and UI have
been composited. Monitor changes affect only this output stage. Clipboard images
remain in the sRGB working space. Missing or unusable profiles fall back with a
status explanation. HDR output and original wide-gamut preservation are outside
this feature.

For automated GUI checks, set `SUISUIVIEW_PROFILE_DIR` to an absolute dedicated
test-profile directory. An invalid or redirected path aborts startup instead of
falling back to personal settings. Test instances use a separate instance scope;
state, book records, and thumbnail caches stay under that directory.

## Bookmarks And State

The bookmark list and its total count load in the background. Loading thumbnails
show a spinner, and search edits reuse the loaded list. Next/previous-file
discovery and file reading also run in the background, with an opening indicator
while the current page remains visible. A sleeping or busy disk can still delay
the result; image quality is unchanged.

Rapid next/previous-file taps are kept in order and shown one book at a time.
Releasing a held key cancels its queued automatic repeats; separate taps remain
queued and may finish after release. While another book is opening or reserved,
the current book's off-screen page prefetch pauses. First-page preparation uses
the destination book's saved view and the active renderer's decode policy so a
compatible prepared image can be reused. These paths keep the existing image
quality and image-cache budgets.

Page requests reuse compatible reads that have already finished. Prefetch checks
whether prepared pixels still exist, and completed pages waiting for the UI have
a byte limit that also covers deferred processing. Navigation and shutdown
commands remain available while delivery waits for room. A single page larger
than that limit can still be delivered to preserve display quality.

On Windows, SuiSuiView keeps its data in these places:

- `%APPDATA%\SuiSuiView\data\`: `suisuiview.db` (settings, window state,
  reading positions and bookmarks; while the app runs, SQLite keeps
  `suisuiview.db-wal` and `suisuiview.db-shm` beside it) and `plugins\`
  (installed plugins and their settings). A profile from SuiSuiView 1.0
  (`state.json` and `books\`) is imported into `suisuiview.db` on the first
  start of a later version and left exactly as it was, so the older version
  still finds it; changes made after the import are only in `suisuiview.db`.
  The 1.0 files can be deleted once you will not go back to 1.0.
- `%APPDATA%\SuiSuiView\diagnostics\`: reports written only when GPU startup
  fails, for bug reports. The newest five are kept, and they contain no file
  names or book titles.
- `%LOCALAPPDATA%\SuiSuiView\cache\bookmark-thumbnails\`: thumbnails of
  bookmarked pages, removed when their bookmarks are.
- `%LOCALAPPDATA%\SuiSuiView\cache\external-open\`: copies of archive pages
  opened with `Ctrl+E`, removed after a day.
- Per-user registry entries (`HKCU`) for file associations, written from
  Settings or by the installer.

To remove everything, unregister file associations in Settings (or uninstall
the MSI), close the app, and delete the folders above. Uninstalling the MSI
keeps the data folders. The Microsoft Store edition keeps `data\` and
`diagnostics\` under `%LOCALAPPDATA%\Packages\<package>\LocalState\` and the
thumbnails under `%LOCALAPPDATA%\Packages\<package>\LocalCache\` instead, and
uninstalling it removes them. The app sends none of this anywhere; the
[privacy policy](https://bk927.github.io/SuiSuiView/privacy/) covers all
editions.

To back up your data or move it to another PC, close every SuiSuiView window
first, then copy the whole `data\` folder: while the app runs, recent changes
can still be in `suisuiview.db-wal`. To go back to a 1.0 backup, close the app,
put its `state.json` and `books\` in `data\` and delete `suisuiview.db`; the
next start imports them again. A `suisuiview.db` that cannot be read is renamed
to `suisuiview.db.unreadable-<time>` and rebuilt from the 1.0 files if they are
still there, otherwise started empty. Saved settings that cannot be read at all
start from defaults. In both cases, and when the database cannot be opened, a
message at the start says so.

Two things are remembered per book:

- Reading position ("이어보기"/resume) is saved automatically as you turn pages,
  so reopening a book returns to where you left off. It can be disabled in
  settings.
- Manual page bookmarks are toggled explicitly and listed in the bookmark
  popover. A bookmark remembers its page by file name, so adding or deleting
  other files in the folder or archive does not move it to another page.

For ZIP, CBZ, 7Z, CB7, RAR and CBR files, the per-book key is based on archive contents, not the
archive path, so moving or renaming the same archive keeps your place and its
bookmarks. A different archive that takes over a name and location is a new
book, and the old record stays with the old contents; turn on "Continue when an
archive is replaced at the same path" (Settings > Reading) to carry the position
and bookmarks over instead. Folders always continue when images are added or
deleted. Opening a single image of a folder does not move the place in a folder
you have read as a book.

If a bookmarked page's file, or the whole book, is deleted, the bookmark is
kept as it was. Opening it says which file no longer exists instead of going
somewhere else, and the bookmark list then dims it with "Page missing" or
"File missing"; bookmarks of the open book whose page is gone are dimmed right
away. No other page shows its star. Delete it from the list when you no longer
need it; if the file comes back, the bookmark works again.

- `B`: toggle a bookmark for the current page.
- `Ctrl+B`: open the bookmark popover.

Display adjustments such as filters, gamma, and inversion are saved globally.
Opening or closing a book resets only rotation and flips.

## Delete And Clipboard

- `Delete`: move the current file to the Recycle Bin.
- `Shift+Delete`: permanently delete after confirmation.
- `Ctrl+Enter`: reveal the current file.
- `Ctrl+E`: open the current page in an external editor.
- `Ctrl+P`: print the page or spread on screen.
- `Ctrl+C`: copy the current page at its own full size, with the rotation and
  corrections you see; of an animation, its first frame. A large photo takes a
  moment, and a message says when it is on the clipboard.
- `Ctrl+Alt+C`: copy the visible page or spread as prepared for the screen,
  which is smaller for large pages.
- `Ctrl+Alt+Shift+C`: copy the page path.

Delete actions operate on real files only. For ZIP, CBZ, 7Z, CB7, RAR and CBR, the delete target is
the whole archive file, never an internal page. For folders and single images,
the target is the current image file.

For archive books, copied page paths use a virtual form such as
`book.cbz::chapter/page001.jpg` because archive-internal pages are not
standalone files.

`Ctrl+E` (Open in external editor) opens the current page in the program
chosen in Settings > General > External editor, or with the Windows default
app for its file type. When that default app is SuiSuiView itself, Windows'
Open with dialog asks which app to use instead (without changing the
default). A page inside an archive is first copied to `external-open` in the
app's cache folder under a name made from the book, the page and the page's
file name; copies older than a day are removed later, so save edits
elsewhere.

`Ctrl+P` (Print, also in the right-click menu) opens the Windows print dialog
and prints what is on screen: the current page, or both pages of a two-page
spread side by side in reading order. The page or spread is scaled to fit the
printable area with its aspect ratio kept and centred; there is no layout
editor. Where Windows shows the classic print dialog, its Current Page option
prints only the current page of a spread. Pages print from the image file
(with EXIF orientation as set), without the view's rotation, flips or
adjustments and without color management, and the window keeps working while
the job runs.

## Roadmap

- [x] Native image and comic viewer.
- [x] Folder, ZIP, and CBZ support.
- [x] Path-independent ZIP/CBZ bookmarks.
- [x] Large-image preview, cache, and display preparation.
- [x] Display effects, fit-mode upscaling, and user-selectable decoders.
- [x] Current-page EXIF, file, and color information.
- [x] 7Z/CB7 read-only archive support.
- [x] CBR/RAR read-only archive support.
- [x] Webtoon-style continuous vertical reading mode.
- [x] Folder and page thumbnail overview for faster navigation.
- [x] A recommended GPU upscaler that suits most pages, on by default.
- [x] JPEG XL and SVG support.
- [x] HEIC/HEIF, JPEG XR and camera RAW through Windows codecs.
- [x] Clip Studio Paint (`.clip`) flattened preview, reusing the same
  embedded-preview path as PSD.
- [x] Show AI generation metadata in the current-page info panel when present:
  Stable Diffusion web UI `parameters` (PNG, or EXIF UserComment in JPEG/WebP),
  ComfyUI prompts and NovelAI prompts and settings.
- [x] WGPU comparison loupe: magnify the processed region under the cursor
  without changing the overall fit or zoom.
- [x] Global brightness and contrast adjustment for dark or aged
  scans, alongside the existing gamma, sharpen, and smooth effects.
- [x] Printing, slideshow, and external editor workflows.
- [ ] Long-term: HDR in two steps. First, show HDR images (PQ/HLG AVIF, JPEG XL,
  HEIF) correctly on ordinary screens; then HDR output on HDR monitors with the
  GPU renderer.

<details>
<summary>Keyboard And Mouse Reference</summary>

### Open And Window

- `F2` or `Ctrl+O`: open a file.
- `F`: open a folder.
- `F4`: close the current book.
- `Esc`: close an open menu, settings, information or adjustment window or the
  comparison first, then leave fullscreen; otherwise exit when enabled in
  settings. While recording a shortcut, cancel recording first.
- `X` or `Ctrl+W`: exit.
- `F11`, `Alt+Enter`, or `N`: fullscreen.
- `M`: maximize or restore; in fullscreen, leave fullscreen.
- `Q`: minimize.
- `Ctrl+A`: always on top.
- `Tab`: go to the buttons of the top bar, which `Space` or `Enter` presses. Any
  other key goes back to the page.

### Page Movement

- `PgDn`, `Down`, `Right`, or `Space`: next page.
- `PgUp`, `Up`, `Left`, `Backspace`, or `Shift+Space`: previous page.
- `Home` / `End`: first or last page.
- `Ctrl+PgDn` / `Ctrl+PgUp`: jump 10 pages.
- `Ctrl+Shift+Right` / `Ctrl+Shift+Left`: jump 100 pages.
- `Shift+PgDn` / `Shift+PgUp`: force a one-page move in two-page mode.
- `Ctrl+Alt+PgDn` / `Ctrl+Alt+PgUp`: random page.
- `]` / `[`: open the next or previous folder or archive beside the current
  book. The current view mode carries over when the target book has no saved
  reading position.

### View

- `0` or `*`: original size.
- `1`, `9`, or `Z`: fit page.
- `8`: fit width.
- `7`: two-page left-to-right.
- `6`: two-page right-to-left.
- `2`: toggle two-page mode.
- `3`: toggle vertical scroll (webtoon) mode. Leaving it brings back the fit from
  before, or fit page in a book that was reopened in this mode.
- The view selector also includes fit height.
- `+` / `-`: zoom in or out.
- `Ctrl++` / `Ctrl+-`: change zoom by 1%.

### Display Effects

- `Ctrl+I`: invert colors.
- `Ctrl+M`: flip horizontal.
- `Ctrl+F`: flip vertical.
- `Ctrl+L` / `Ctrl+R`: rotate left or right by 90°.
- `Alt+Up`: undo the rotation. `Alt+Left`, `Alt+Right`, `Alt+Down`: set it to
  270°, 90° or 180°, whatever it was before.
- `U`, `I`, `S`: change display filter.
- `Ctrl+G`: toggle gamma correction.

The top-bar compare toggle opens a shared-scale A/B view of the actual display
chain. Both sides start from the current settings. While it is on, a comparison
controls panel shows A (left) and B (right) side by side: select existing
Anime4K, CuNNy, ACNet, ArtCNN, or other available methods and corrections for
each independently; missing or unsupported choices show a reason. Below them,
choose split wipe or synchronized side-by-side viewing, the wipe position and the
cached-result loupe. Each side's corrections and quality settings start
collapsed. Without WGPU effects the panel shows only that reason. The panel
can be moved or collapsed; closing it or the top-bar toggle turns comparison
off.

### Mouse

- Drag to pan.
- Mouse wheel moves pages by default.
- `Ctrl+mouse wheel` or a trackpad pinch: zoom toward the pointer. The keys and
  toolbar buttons keep the middle of the window in place. Vertical view keeps
  the place at the top of the window instead.
- Double-click: maximize or restore; in fullscreen, leave fullscreen.
- Middle-click: fullscreen.
- `Ctrl+middle-click`: return to 100%.

</details>

## Optional Stall Diagnostics

Support builds compiled with `--features stall-diagnostics` can record slow
operations locally when `SUISUIVIEW_STALL_LOG` names a new absolute output file.
Create its parent directory first. Without that environment variable, diagnostics
stay off; default builds compile the instrumentation out entirely.

Close all running SuiSuiView windows before starting a diagnostic session. If
your support build includes `start-stall-diagnostics.cmd`, double-click it beside
`suisuiview.exe`, use the viewer normally, then close the viewer. Its
`stall-diagnostics` folder contains the new report. Starting the executable
directly returns to normal operation without recording.

The report contains fixed operation names, UI/background roles and relative
timings, plus session and dropped-sample markers. It excludes file names, paths,
book IDs, page numbers, settings, image contents and error text. Nothing is
uploaded. Completed operations taking at least 100 ms are recorded; an independent
worker also samples operations still running after one second. Each session is
limited to 2 MiB. Existing reports are never overwritten. Use an SSD destination
when investigating HDD idle/wake behavior so diagnostic writes do not wake that HDD.
These timings identify where time was spent; a slow background operation alone
does not establish that the UI was unresponsive.

## License

SuiSuiView is licensed under `GPL-3.0-only`. See [LICENSE](./LICENSE) and
[third-party notices](./THIRD_PARTY_NOTICES.txt). Free Windows x64 builds are
available on GitHub Releases, and a paid Microsoft Store edition with the same
core open-source viewer is planned. See [Availability](#availability).
