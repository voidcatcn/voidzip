# VoidZip

[简体中文](../README.md) | **English** | [हिन्दी](README.hi.md) | [Español](README.es.md) | [العربية](README.ar.md) | [Français](README.fr.md) | [বাংলা](README.bn.md) | [Português (Brasil)](README.pt-BR.md) | [Русский](README.ru.md) | [اردو](README.ur.md)

VoidZip is a native compression application built with Rust and [Rune](https://github.com/anomalyco/rune). The interface, archive engine, and background tasks all run locally; no files are uploaded.

## Capabilities

| Format | Browse | Extract | Create | Backend |
| --- | --- | --- | --- | --- |
| ZIP | Supported | Supported | Supported | [`zip`](https://crates.io/crates/zip) |
| 7Z | Supported | Supported | Supported | [`sevenz-rust2`](https://crates.io/crates/sevenz-rust2) |
| RAR | Supported | Supported | Not supported | [`unrar`](https://crates.io/crates/unrar) |
| VZ | Supported | Supported | Supported | Native VZ v2 backend (reads v1) |

RAR is read-only because `unrar` does not provide an archive creation API.

## VZ v2 custom format

VZ is VoidZip's custom container. The complete binary specification is in [`docs/VZ_FORMAT.md`](VZ_FORMAT.md). The current writer emits VZ v2 while the reader also supports legacy VZ v1 archives.

- **Multi-codec blocks:** when blocks are enabled, data is split by `block_size_mib`. Automatic per-block selection defaults to **TOP4** (LZMA2, Brotli, LZMA, PPMd), with **TOP2** (LZMA2, Brotli) and **Full 8 codecs** available. Candidates run in parallel under the thread/memory budget and share the current best byte limit; streaming encoders stop as soon as they reach or exceed it, and multithreaded LZMA2 receives the same cancellation flag. If nothing gets smaller, the block falls back to an unfiltered Stored block.
- **3-bit codec table:** each block has a fixed 3-bit codec code packed LSB-first into `ceil(block_count * 3 / 8)` bytes. Stored blocks use a separate flag and do not consume a codec slot.
- **Compact VZ v2 index:** block and entry records use varint encoding. Block logical/stored offsets are derived from cumulative sizes, v2 entry offsets are derived from file order, and paths use prefix coding against the previous entry. The raw index is automatically Zstandard-compressed when smaller (higher levels for small indexes), with encoding type and decoded length recorded. Legacy v1 40-byte block records and 32-byte entry headers remain readable.
- **Archive codec:** Zstd by default. It is also recorded for single-codec and Stored blocks.
- **Automatic block size:** the Create VZ page provides an Auto button (accessible label “Auto block size”). It runs a parallel LZMA2 proxy search over 1/2/4/8/…/4096 MiB candidates (screening level capped at 6, still including the real 3-bit table, block records, and index), then refines integer MiB values near the initial optimum with a 0.1% confidence threshold. Final creation uses the selected preset at full strength.
- **Solid data:** files can first be sorted by extension and path (enabled by default), then grouped by `solid_data_size_mib`; with blocks enabled, solid groups are split by `block_size_mib`.
- **Resource controls:** compression levels 0-9, dictionary size, CPU thread count, and memory budget. Block jobs and per-block codec candidates share the same concurrency cap; worker count is bounded by both threads and memory.
- **Codec-specific parameters:** LZMA/LZMA2 expose `lc`/`lp`/`pb` and BT4/HC4 match finders (4-byte binary tree enabled by default); Zstd and Brotli window logs and PPMd order are configurable; DEFLATE follows compression level; LZ4/Snappy use built-in speed presets.
- **Advanced filters:** x86 executable blocks try both merged BCJ2 and four-stream split BCJ2 (MAIN/CALL/JUMP/RC compressed independently). V2 merged blocks record `filtered_size`; legacy v1 merged payloads are recovered under a bounded safety limit. ARM, ARM64, ARM Thumb, PowerPC, SPARC, IA-64, and RISC-V executables select their architecture BCJ via ELF/PE/Mach-O headers; audio/video files try Delta. The forward chain is always Delta → BCJ/BCJ2, reversed on decode, and a filter is kept only when it produces a smaller stored block.
- **Planner optimization:** after extension sorting, when the block size is below the solid-group limit and the group truly needs splitting, major extension boundaries seal blocks after a block reaches 1/8 of its size limit. This reduces mixing executables, text, and media while keeping single-block solid groups intact.
- **Persistent settings:** Settings has General, Context menu, and VZ format sections. VZ settings are stored per user as JSON (on Windows, `%LOCALAPPDATA%\VoidZip\settings.json`); interface language is stored in `language.json` and applies to new archives, the UI, and context-menu “Compress to Smallest”.
- **Safe reading:** header/index/payload CRCs plus per-block stored and raw CRC32 checks; strict checks for offsets, sizes, 3-bit table length, reserved bits, path traversal, duplicate paths, and platform case collisions; output length must match the declaration.

### Compression library choices

High-performance Rust implementations come first; for Zstd, where maturity and native performance are critical, VoidZip uses the widely validated official C library:

| Codec | Implementation |
| --- | --- |
| Zstd | `zstd` / `zstd-sys` (native C zstd library with `zstdmt`) |
| LZMA / LZMA2 | `lzma-rust2` (Rust, BT4/HC4, multithreaded LZMA2) |
| DEFLATE | `flate2` + `zlib-rs` (Rust backend) |
| Brotli | `brotli` (Rust) |
| LZ4 | `lz4_flex` (Rust, safe encode/decode by default) |
| Snappy | `snap` (Rust) |
| PPMd | `ppmd-rust` (Rust, `#![forbid(unsafe_code)]`) |
| CRC32 | `crc32fast` (Rust with SIMD acceleration) |

## Official Rust library

The official VZ Rust library lives in [`crates/voidzip-vz`](../crates/voidzip-vz/README.md) as package `voidzip-vz` and library `voidzip_vz`. The VoidZip app, CLI, and benchmark example depend on it directly, keeping one synchronized VZ implementation and version across the repository. Its public API covers creation, listing, extraction, diskless verification, automatic block-size recommendation, plus public `format` and `options` modules.

## General features

- Native file picker for opening ZIP / 7Z / RAR / VZ archives and selecting files or folders to create archives.
- Optional automatic selection for ZIP/7Z: trial-compress candidates within the thread budget and pick the smallest result. The 7Z candidates also share the current best-size limit and stop early when exceeded. Defaults use compatible DEFLATE / LZMA2; automatic mode is slower and extreme ZIP codecs may reduce third-party compatibility.
- Drag and drop: a single supported archive opens directly; other files or folders enter the create-archive flow.
- Background compression, extraction, and VZ automatic block-size calculation keep the UI responsive. Completion wakes the Rune state loop through a channel.
- Archive inspection shows path, original size, compressed size, compression ratio, encryption status, and a native container marker for VZ.
- Safe extraction: ZIP uses closed path validation, 7Z uses the backend's safe path joining, RAR uses the backend's base-directory extraction API, and VZ uses custom path and CRC checks.
- Atomic persistence: ZIP, 7Z, and VZ creation write a temporary file in the target directory, call `flush` + `sync_all`, then atomically replace the target; failures do not truncate or damage an existing archive.
- Diskless integrity verification: `voidzip test` decodes and verifies compressed streams and CRCs without creating a temporary extraction directory.
- Automatic extraction-directory avoidance: creates `<archive-name>` by default, or `<archive-name> (2)` when it exists, without silently overwriting an existing directory.
- Duplicate top-level input names are de-duplicated automatically, for example `same.txt` and `same (2).txt`.
- 10-language interface (Simplified Chinese, English, Hindi, Spanish, Arabic, French, Bengali, Brazilian Portuguese, Russian, Urdu), including RTL mirroring for Arabic and Urdu, with a cold-gray/amber visual system, top workbench navigation, archive inspector, headless scenes, and baseline accessibility semantics.
- Shortcuts: `Ctrl/⌘ + O` opens an archive; `Ctrl/⌘ + N` opens the Create page.

## Internationalization (i18n)

- Interface text, status messages, settings, and file-dialog titles are loaded from local catalogs. Select any of the 10 languages in **Settings → General**; changes apply immediately and are saved to the current user's `language.json`.
- Arabic and Urdu enable RTL layout mirroring. Technical names such as ZIP, 7Z, VZ, LZMA2, and BCJ2 keep their standard spelling.
- Translations live in `locales/*.json`. `src/i18n.rs` provides a typed language enum, placeholder validation, and English/Chinese fallbacks; no online translation service is used.
- Set `VOIDZIP_LANG=zh-CN|en|hi|es|ar|fr|bn|pt-BR|ru|ur` to override the initial UI language for automation and screenshot verification.
- This README is available in all 10 languages; the switcher is at the top of each document.

## Run

```powershell
cargo run
```

Release build:

```powershell
cargo build --release
```

## CLI

`voidzip.exe` also provides a headless CLI that shares the same archive engine, VZ automatic block-size selection, and parallel compression implementation as the desktop app.

```powershell
# Create ZIP / 7Z / VZ (format inferred from the output extension)
voidzip create -o backup.zip photos/
voidzip create -o backup.7z --auto-best photos/
voidzip create -o backup.vz --vz-preset top4 --auto-block-size photos/

# With an explicit format and no -o, create a non-conflicting file beside the input
voidzip create --format vz --auto-block-size photos/

# Machine-readable JSON, listing, extraction, and diskless integrity checks
voidzip create -o backup.vz --json photos/
voidzip list backup.vz --json
voidzip extract backup.vz -o restore/
voidzip test backup.vz
voidzip --help
voidzip create --help
```

- Exit codes: `0` success, `1` runtime/archive error, `2` invalid usage; a closed pipe (`BrokenPipe`) is treated as normal completion.
- VZ options: `--vz-preset top2|top4|full`, `--block-size <MiB>`, `--auto-block-size`, `--no-blocks`, `--solid-size`, `--dictionary`, `--level`, `--threads`, `--memory`, `--archive-codec`, `--no-filters`, `--no-extension-sort`, `--no-bt4`.
- ZIP/7Z automatic selection uses at most 4 / 2 candidate workers bounded by CPU parallelism. The desktop “Compress to Smallest” runs ZIP, 7Z, and VZ candidates in parallel and atomically copies the smallest result.

### Windows context menu

The classic Windows 10 menu and Windows 11 Explorer Command menu share a native `IExplorerCommand` extension. The install script builds the app and `voidzip_shell.dll`, then writes the menu and COM class under the current user's `HKEY_CURRENT_USER\Software\Classes`:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/install-shell-menu.ps1
```

You can also open **Settings → Context menu** in the app to manage the master switch, four submenu visibility switches, **Apply settings**, and **Open app folder**. The **VZ format** section manages every VZ option without editing the registry or JSON by hand.

After enabling, right-click one or more selected files/folders in Explorer to show the **VoidZip** submenu:

- **Open compression UI**: open the Create page with the selection preloaded.
- **Compress to ZIP**: create a standard ZIP in the selected location.
- **Compress to 7Z**: create a standard 7Z in the selected location.
- **Compress to Smallest**: trial-compress ZIP, 7Z, and VZ automatic selections and keep the smallest file; the VZ candidate uses the saved VZ settings.

Generated archives append ` (2)` when a file with the same name exists, so existing archives are never overwritten. The app and scripts write only to the current user's profile, do not modify system-wide registry keys, and require no administrator rights.

Remove the menu:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/uninstall-shell-menu.ps1
```

If the menu does not appear immediately, reopen an Explorer window. `voidzip.exe` and `voidzip_shell.dll` must stay in the same directory.

Rune is pinned to commit `ac6d27555f25efcffcc41497b37015dd3c9a1e0d`; matching branch dependencies are locked by the same revision in the root `Cargo.toml` `[patch.crates-io]` section.

### Windows linking note

On Windows, `unrar_sys 0.5.8` references Registry and Cryptography API symbols without declaring `advapi32`. `build.rs` adds only that system library and does not modify third-party source.

## Verification

```powershell
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo test --bin voidzip minimum_window_and_large_text_have_no_fixed_element_overflow
cargo test --bin voidzip all_languages_render_without_fixed_overflow_at_minimum_window
```

Every UI change must pass the minimum-window + 125% text-scale overflow gate. Coverage includes empty, archive, create, ZIP auto, VZ create, loading, error, context-menu settings, and language settings pages, and checks every one of the 10 languages for fixed-size overflow. Rune headless rendering has also verified `1180×780` and `960×640 + 125%` screenshots for `create-vz` and `settings-vz`.

Test coverage includes:

- ZIP and 7Z creation, listing, and extraction round trips.
- VZ unified API create/list/extract round trips; every codec round trip; BCJ2/Delta and combined filter round trips; 3-bit table cross-byte and padding validation; solid grouping and extension sorting; custom LZMA2 with blocks disabled; automatic block-size results; path-traversal and corruption rejection.
- VZ automatic selection: TOP2/TOP4/Full preset round trips and header records; cancellation under the shared limit for every encoder; 16 KiB checkpoints and early stop; Stored fallback for incompressible data.
- Real RAR fixture listing and extraction.
- Diskless integrity checks for every format, ZIP path-traversal blocking, preserving old targets on failed creation, atomic replacement, and temporary-file cleanup.
- CLI argument parsing, help/version, JSON output, ZIP/7Z/VZ round trips, automatic block sizing, and 0/1/2 exit codes.
- Duplicate top-level input names, extraction-directory avoidance, and extension normalization.
- Context-menu task construction, settings-page save interactions, and VZ settings JSON round trips.

Rune headless rendering:

```powershell
cargo run -- --snap artifacts/archive.png --scene archive
cargo run -- --snap artifacts/create.png --scene create
cargo run -- --snap artifacts/create-vz.png --scene create-vz
cargo run -- --snap artifacts/settings-vz.png --scene settings-vz
```

Available scenes: `empty`, `archive`, `create`, `create-auto`, `create-vz`, `create-long`, `settings`, `settings-general`, `settings-off`, `settings-vz`, `busy`, `loading`, `error`.

The VZ benchmark example first runs automatic block-size selection, then creates and verifies an archive at the selected block size:

```powershell
cargo run --release --example vz_bench -- <input> <output.vz> [threads] [top2|top4|full]
```

## Project structure

```text
src/
  archive.rs             # format detection, unified API, atomic persistence, integrity checks
  archive/parallel.rs    # bounded parallel worker pool shared by ZIP/7Z auto selection
  archive/zip.rs         # ZIP backend
  archive/sevenz.rs      # 7Z backend
  archive/rar.rs         # read-only RAR backend
  cli.rs                 # hand-written CLI parser, JSON output, subcommands
  app_settings.rs        # per-user VZ and language settings, atomic persistence
  i18n.rs                # 10-language enum, embedded catalogs, placeholder formatting, RTL metadata
  shell_menu.rs          # Windows HKCU context-menu registration/removal
  main.rs                # Rune app, file dialogs, background tasks, UI
  lib.rs                 # testable archive library and CLI entry point
crates/voidzip-vz/
  Cargo.toml           # official VZ crate manifest and dependency set
  src/lib.rs           # create/read/extract/verify, options, errors and public API
  src/options.rs       # VZ configuration, codec enum and search presets
  src/format.rs        # header, index, 3-bit table, CRC and validation
  src/codec.rs         # eight block codecs, limited writer and cancellation
  src/filter.rs        # BCJ, BCJ2, Delta and file-type detection
  src/planner.rs       # extension sorting, solid grouping and block planning
docs/VZ_FORMAT.md        # VZ v2 binary specification (reads v1)
locales/                 # nine reviewed translation catalogs (Simplified Chinese is the source)
docs/README.*.md         # README translations for the other nine languages
windows/shell/           # standalone Rust IExplorerCommand Shell extension
scripts/                 # context-menu install/remove scripts
```

Design principle: the UI depends only on the format-neutral `voidzip::archive` API; the VZ implementation lives in the `voidzip-vz` crate and is shared by the app, CLI, and examples, while other format details stay in their own modules.

## Known limitations

- Password prompts are not implemented; encrypted archives return backend errors.
- VZ v2 does not include encryption, volumes, recovery records, or in-archive editing; the reader supports v1/v2 while the writer emits v2 and still rejects unknown versions, flags, and reserved bits.
- In-archive editing, single-entry extraction, and exact progress percentages are not implemented.
- Symbolic links are explicitly rejected during creation and extraction to prevent path escapes.
- Extraction additionally rejects case-only path collisions on Windows/macOS to avoid overwrites.
- Rune's pre-release text stack logs ICU word-segmentation warnings for CJK text; glyphs, RTL, and the 10-language minimum-window layout are verified, and the warning is an upstream logging issue.
