# voidzip-vz

Official Rust library for the **VoidZip VZ** archive format.

`voidzip-vz` is the shared VZ implementation used directly by the VoidZip desktop application and CLI. There is no duplicated VZ backend in the application: both read/write the same VZ v2 container, while remaining backwards compatible with VZ v1 archives.

## Features

- VZ v2 creation and reading with v1 compatibility
- Block-level compression with 3-bit codec records
- Automatic per-block codec search (`Top2`, `Top4`, `Full`)
- Automatic block-size recommendation
- Zstd, LZMA, LZMA2, DEFLATE, Brotli, LZ4, Snappy and PPMd codecs
- Multi-architecture BCJ, merged/split BCJ2 and Delta filters
- Extension-aware solid grouping and block planning
- Atomic archive output with CRC32 verification
- Public `format` module for header and index inspection/encoding

## Usage

```toml
[dependencies]
voidzip-vz = { path = "crates/voidzip-vz" }
```

```rust
use std::path::PathBuf;
use voidzip_vz::{VzOptions, create_archive, extract_archive, read_archive, verify_archive};

fn main() -> voidzip_vz::Result<()> {
    let options = VzOptions::default();
    let report = create_archive(
        &[PathBuf::from("photos")],
        "photos.vz",
        &options,
    )?;

    let summary = read_archive("photos.vz")?;
    verify_archive("photos.vz")?;
    extract_archive("photos.vz", "restore")?;

    println!("created {} entries in {} blocks", report.entry_count, report.block_count);
    println!("archive has {} entries", summary.entry_count);
    Ok(())
}
```

For automatic block-size selection, call `recommend_block_size(&inputs, &options)` before creating the final archive. For format-level inspection, see the publicly exported `format` module and the VZ specification in the repository (`docs/VZ_FORMAT.md`).

## Compatibility

- Latest format version: VZ v2 (`format::VERSION`)
- Legacy read support: VZ v1 (`format::VERSION_V1`)
- Repository: <https://github.com/voidcatcn/voidzip>

## License

Mozilla Public License Version 2.0 (MPL-2.0). See [LICENSE](LICENSE).
