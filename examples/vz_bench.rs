//! VZ creation benchmark.
//!
//! Usage:
//!   cargo run --release --example vz_bench -- <input> <output.vz> [threads]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use voidzip::archive::{ArchiveCodec, VzOptions, create_vz_archive};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 || args.len() > 3 {
        eprintln!("用法：vz_bench <input> <output.vz> [threads]");
        return ExitCode::from(2);
    }
    let input = PathBuf::from(&args[0]);
    let output = PathBuf::from(&args[1]);
    let threads = match args.get(2) {
        Some(value) => match value.parse::<u16>() {
            Ok(value) if value >= 1 => value,
            _ => {
                eprintln!("threads 必须是 1-256 的整数");
                return ExitCode::from(2);
            }
        },
        None => std::thread::available_parallelism()
            .map(|value| value.get().min(256) as u16)
            .unwrap_or(4),
    };

    let raw_bytes = match input_size(&input) {
        Ok(value) if value > 0 => value,
        Ok(_) => {
            eprintln!("输入目录中没有可压缩的数据");
            return ExitCode::from(2);
        }
        Err(error) => {
            eprintln!("无法统计输入大小：{error}");
            return ExitCode::from(1);
        }
    };
    let block_size_mib = raw_bytes.div_ceil(1024 * 1024).clamp(1, 4096);

    let options = VzOptions {
        block_enabled: true,
        block_size_mib,
        auto_block_codec: true,
        archive_codec: ArchiveCodec::Zstd,
        compression_level: 9,
        dictionary_size_mib: 64,
        solid_data_size_mib: block_size_mib,
        threads,
        memory_mib: 4096,
        lzma_lc: 3,
        lzma_lp: 0,
        lzma_pb: 2,
        zstd_window_log: 27,
        brotli_lgwin: 24,
        ppmd_order: 16,
        delta_distance: 4,
        bcj2_auto: true,
        extension_sort: true,
        bt4: true,
        delta_auto: true,
    }
    .normalized();

    let started = Instant::now();
    let report = match create_vz_archive(&[input], &output, &options) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("VZ 创建失败：{error}");
            return ExitCode::from(1);
        }
    };
    let elapsed = started.elapsed();
    let ratio = if raw_bytes == 0 {
        0.0
    } else {
        report.archive_size as f64 / raw_bytes as f64 * 100.0
    };

    println!("raw_bytes={raw_bytes}");
    println!("archive_bytes={}", report.archive_size);
    println!("ratio_percent={ratio:.3}");
    println!("elapsed_ms={}", elapsed.as_millis());
    println!("entries={}", report.entry_count);
    println!("threads={}", options.threads);
    println!("block_size_mib={}", options.block_size_mib);
    println!("algorithm={}", report.algorithm);
    ExitCode::SUCCESS
}

fn input_size(path: &Path) -> std::io::Result<u64> {
    if path.is_file() {
        return Ok(path.metadata()?.len());
    }
    walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .try_fold(0_u64, |total, entry| {
            Ok(total.saturating_add(entry.metadata().map_err(std::io::Error::from)?.len()))
        })
}
