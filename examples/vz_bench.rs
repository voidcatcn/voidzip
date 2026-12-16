//! VZ creation benchmark with automatic block-size selection.
//!
//! Usage:
//!   cargo run --release --example vz_bench -- <input> <output.vz> [threads] [top2|top4|full]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use voidzip::archive::{
    ArchiveCodec, VzOptions, VzSearchPreset, create_vz_archive, open_archive,
    recommend_vz_block_size,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 || args.len() > 4 {
        eprintln!("用法：vz_bench <input> <output.vz> [threads] [top2|top4|full]");
        return ExitCode::from(2);
    }
    let input = PathBuf::from(&args[0]);
    let output = PathBuf::from(&args[1]);
    let threads = match args.get(2) {
        Some(value) => match value.parse::<u16>() {
            Ok(value) if (1..=256).contains(&value) => value,
            _ => {
                eprintln!("threads 必须是 1-256 的整数");
                return ExitCode::from(2);
            }
        },
        None => std::thread::available_parallelism()
            .map(|value| value.get().min(256) as u16)
            .unwrap_or(4),
    };
    let preset = match args.get(3).map(String::as_str) {
        None | Some("top4") => VzSearchPreset::Top4,
        Some("top2") => VzSearchPreset::Top2,
        Some("full") => VzSearchPreset::Full,
        Some(_) => {
            eprintln!("preset 必须是 top2、top4 或 full");
            return ExitCode::from(2);
        }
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
    let total_mib = raw_bytes.div_ceil(1024 * 1024).clamp(1, 4096);

    let options = VzOptions {
        block_enabled: true,
        block_size_mib: total_mib,
        auto_block_codec: true,
        search_preset: preset,
        archive_codec: ArchiveCodec::Zstd,
        compression_level: 9,
        dictionary_size_mib: 64,
        solid_data_size_mib: total_mib,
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

    let total_started = Instant::now();
    let recommendation = match recommend_vz_block_size(std::slice::from_ref(&input), &options) {
        Ok(recommendation) => recommendation,
        Err(error) => {
            eprintln!("VZ 自动块大小搜索失败：{error}");
            return ExitCode::from(1);
        }
    };
    let block_search_ms = total_started.elapsed().as_millis();

    let final_options = VzOptions {
        block_size_mib: recommendation.block_size_mib,
        ..options
    }
    .normalized();
    let create_started = Instant::now();
    let report = match create_vz_archive(&[input], &output, &final_options) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("VZ 创建失败：{error}");
            return ExitCode::from(1);
        }
    };
    let final_create_ms = create_started.elapsed().as_millis();
    let total_ms = total_started.elapsed().as_millis();
    if let Err(error) = open_archive(&output) {
        eprintln!("VZ 完整性验证失败：{error}");
        return ExitCode::from(1);
    }

    let ratio = report.archive_size as f64 / raw_bytes as f64 * 100.0;
    println!("raw_bytes={raw_bytes}");
    println!("archive_bytes={}", report.archive_size);
    println!("ratio_percent={ratio:.3}");
    println!("preset={}", preset.label());
    println!("threads={}", final_options.threads);
    println!("solid_size_mib={}", final_options.solid_data_size_mib);
    println!("selected_block_size_mib={}", recommendation.block_size_mib);
    println!(
        "compared_block_sizes={}",
        recommendation.compared_candidates
    );
    println!(
        "verified_block_sizes={}",
        recommendation.verified_candidates
    );
    println!("recommended_archive_bytes={}", recommendation.archive_size);
    println!("block_count={}", recommendation.block_count);
    println!("codec_table_bytes={}", recommendation.codec_table_bytes);

    println!("block_search_ms={block_search_ms}");
    println!("final_create_ms={final_create_ms}");
    println!("total_ms={total_ms}");
    println!("entries={}", report.entry_count);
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
