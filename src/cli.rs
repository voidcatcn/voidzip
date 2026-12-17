//! Command-line interface for VoidZip.
//!
//! The CLI shares the same tested archive engine as the desktop UI. It is
//! intentionally built on the standard library so the binary does not need a
//! second argument-parsing dependency tree.

use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_json::{Value, json};

use crate::archive::{
    ArchiveCodec, ArchiveError, ArchiveFormat, ArchiveSummary, CompressionPolicy,
    VzBlockSizeRecommendation, VzOptions, VzSearchPreset, create_archive_with_policy,
    create_vz_archive, extract_archive, open_archive, recommend_vz_block_size, test_archive,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const GLOBAL_HELP: &str = "\
VoidZip - 原生压缩软件

用法：
  voidzip <命令> [选项] ...
  voidzip [图形界面选项]

命令：
  create     创建 ZIP、7Z 或 VZ 压缩包
  list       列出压缩包内容
  extract    解压压缩包
  test       校验压缩包完整性
  help       显示命令帮助
  version    显示版本

全局选项：
  -h, --help       显示帮助
  -V, --version    显示版本

示例：
  voidzip create -o backup.zip photos/
  voidzip create -o backup.vz --vz-preset top4 --auto-block-size photos/
  voidzip list backup.vz --json
  voidzip extract backup.vz -o restore/
  voidzip test backup.vz";

const CREATE_HELP: &str = "\
用法：voidzip create [选项] <输入>...

创建一个新的 ZIP、7Z 或 VZ 压缩包，已有目标会通过同目录临时文件原子替换。

选项：
  -o, --output <路径>       输出压缩包路径
  -f, --format <格式>       auto、zip、7z 或 vz（默认从 -o 扩展名推断）
      --auto-best           ZIP/7Z 试压所有候选算法并选择最小结果
      --json                输出 JSON 报告
  -h, --help                显示本帮助

VZ 选项：
      --vz-preset <预设>    top2、top4（默认）或 full
      --block-size <MiB>    固定块大小，默认 4 MiB
      --auto-block-size     自动选择块大小（会先执行并行筛选）
      --no-blocks           关闭块级自动选码
      --solid-size <MiB>    固实数据大小，默认 64 MiB
      --dictionary <MiB>    字典大小，默认 16 MiB
      --level <0-9>         压缩等级，默认 6
      --threads <数量>      CPU 线程预算
      --memory <MiB>        内存预算
      --archive-codec <算法>
                            zstd（默认）、lzma、lzma2、deflate、brotli、
                            lz4、snappy 或 ppmd
      --no-filters          关闭 BCJ2 与 Delta 自动过滤器
      --no-extension-sort   关闭按扩展名排序
      --no-bt4              关闭 LZMA/LZMA2 的 Binary Tree 4-byte 匹配器

未指定 -o 时，需要通过 --format 明确指定 zip、7z 或 vz。";

const LIST_HELP: &str = "\
用法：voidzip list [选项] <压缩包>

列出 ZIP、7Z、RAR 或 VZ 压缩包中的条目。

选项：
      --json      输出稳定 JSON
  -h, --help      显示本帮助";

const EXTRACT_HELP: &str = "\
用法：voidzip extract [选项] <压缩包>

解压 ZIP、7Z、RAR 或 VZ 压缩包。

选项：
  -o, --output <目录>   解压目录（默认使用归档旁唯一的同名目录）
      --json            输出 JSON 报告
  -h, --help            显示本帮助";

const TEST_HELP: &str = "\
用法：voidzip test [选项] <压缩包>

完整解码并校验压缩流和校验和，不向磁盘写入解压文件。

选项：
      --json      输出稳定 JSON
  -h, --help      显示本帮助";

#[derive(Debug)]
enum CliError {
    Usage(String),
    Runtime(String),
    Output(io::Error),
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    fn runtime(message: impl Into<String>) -> Self {
        Self::Runtime(message.into())
    }
}

impl Display for CliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Usage(message) | Self::Runtime(message) => formatter.write_str(message),
            Self::Output(error) => Display::fmt(error, formatter),
        }
    }
}

impl From<ArchiveError> for CliError {
    fn from(error: ArchiveError) -> Self {
        Self::Runtime(error.to_string())
    }
}

impl From<io::Error> for CliError {
    fn from(error: io::Error) -> Self {
        Self::Runtime(error.to_string())
    }
}

type CliResult<T> = std::result::Result<T, CliError>;

/// Run the CLI only when the first argument is an explicit CLI command or the
/// global help/version switch. Everything else is left to Rune or the Windows
/// shell-menu entry points.
pub fn try_run(args: &[OsString]) -> Option<i32> {
    if !is_cli_invocation(args) {
        return None;
    }
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    Some(run_with_writers(args, &mut stdout, &mut stderr))
}

fn is_cli_invocation(args: &[OsString]) -> bool {
    args.first()
        .and_then(|arg| arg.to_str())
        .is_some_and(|arg| {
            matches!(
                arg,
                "create"
                    | "list"
                    | "extract"
                    | "test"
                    | "help"
                    | "version"
                    | "-h"
                    | "--help"
                    | "-V"
                    | "--version"
            )
        })
}

fn run_with_writers(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    match dispatch(args, out) {
        Ok(()) => 0,
        Err(CliError::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(CliError::Usage(message)) => {
            let _ = writeln!(err, "错误：{message}");
            let _ = writeln!(err, "使用 `voidzip --help` 查看用法。");
            2
        }
        Err(CliError::Runtime(message)) => {
            let _ = writeln!(err, "错误：{message}");
            1
        }
        Err(CliError::Output(error)) => {
            let _ = writeln!(err, "错误：无法写入标准输出：{error}");
            1
        }
    }
}

fn dispatch(args: &[OsString], out: &mut dyn Write) -> CliResult<()> {
    let Some(command) = args.first().and_then(|arg| arg.to_str()) else {
        return Err(CliError::usage("缺少命令"));
    };
    match command {
        "-h" | "--help" => write_output(out, format_args!("{GLOBAL_HELP}")),
        "-V" | "--version" | "version" => write_output(out, format_args!("voidzip {VERSION}")),
        "help" => show_help(&args[1..], out),
        "create" => {
            if has_help_flag(&args[1..]) {
                write_output(out, format_args!("{CREATE_HELP}"))
            } else {
                run_create(&args[1..], out)
            }
        }
        "list" => {
            if has_help_flag(&args[1..]) {
                write_output(out, format_args!("{LIST_HELP}"))
            } else {
                run_list(&args[1..], out)
            }
        }
        "extract" => {
            if has_help_flag(&args[1..]) {
                write_output(out, format_args!("{EXTRACT_HELP}"))
            } else {
                run_extract(&args[1..], out)
            }
        }
        "test" => {
            if has_help_flag(&args[1..]) {
                write_output(out, format_args!("{TEST_HELP}"))
            } else {
                run_test(&args[1..], out)
            }
        }
        other => Err(CliError::usage(format!("未知命令：{other}"))),
    }
}

fn show_help(args: &[OsString], out: &mut dyn Write) -> CliResult<()> {
    match args.first().and_then(|arg| arg.to_str()) {
        None | Some("--help") | Some("-h") => write_output(out, format_args!("{GLOBAL_HELP}")),
        Some("create") => write_output(out, format_args!("{CREATE_HELP}")),
        Some("list") => write_output(out, format_args!("{LIST_HELP}")),
        Some("extract") => write_output(out, format_args!("{EXTRACT_HELP}")),
        Some("test") => write_output(out, format_args!("{TEST_HELP}")),
        Some(other) => Err(CliError::usage(format!("未知命令：{other}"))),
    }
}

fn has_help_flag(args: &[OsString]) -> bool {
    args.iter()
        .take_while(|arg| arg.as_os_str() != "--")
        .any(|arg| matches!(arg.to_str(), Some("-h" | "--help")))
}

#[derive(Clone, Debug, Default)]
struct CreateOptions {
    inputs: Vec<PathBuf>,
    output: Option<PathBuf>,
    format: Option<ArchiveFormat>,
    auto_best: bool,
    auto_block_size: bool,
    json: bool,
    vz: VzOptions,
    vz_option_used: bool,
}

struct CreatedArchive {
    format: ArchiveFormat,
    path: PathBuf,
    algorithm: String,
    entry_count: usize,
    archive_size: u64,
    block_size_mib: Option<u64>,
    recommendation: Option<VzBlockSizeRecommendation>,
}

fn run_create(args: &[OsString], out: &mut dyn Write) -> CliResult<()> {
    let options = parse_create_options(args)?;
    if options.inputs.is_empty() {
        return Err(CliError::usage("create 至少需要一个输入文件或文件夹"));
    }

    let (format, destination) = resolve_create_target(&options)?;
    if format == ArchiveFormat::Vz && options.auto_best {
        return Err(CliError::usage(
            "--auto-best 仅适用于 ZIP 与 7Z；VZ 会自动选择块压缩算法",
        ));
    }
    if format != ArchiveFormat::Vz && options.vz_option_used {
        return Err(CliError::usage("VZ 选项只能与 VZ 格式一起使用"));
    }
    if format == ArchiveFormat::Vz && options.auto_block_size && !options.vz.block_enabled {
        return Err(CliError::usage(
            "--auto-block-size 不能与 --no-blocks 同时使用",
        ));
    }
    if format == ArchiveFormat::Vz {
        options
            .vz
            .validate()
            .map_err(|message| CliError::usage(format!("VZ 参数无效：{message}")))?;
    }

    let created = match format {
        ArchiveFormat::Vz => {
            let mut vz_options = options.vz;
            let recommendation = if options.auto_block_size {
                Some(recommend_vz_block_size(&options.inputs, &vz_options)?)
            } else {
                None
            };
            if let Some(recommendation) = &recommendation {
                vz_options.block_size_mib = recommendation.block_size_mib;
            }
            let report = create_vz_archive(&options.inputs, &destination, &vz_options)?;
            CreatedArchive {
                format,
                path: destination,
                algorithm: report.algorithm,
                entry_count: report.entry_count,
                archive_size: report.archive_size,
                block_size_mib: vz_options
                    .block_enabled
                    .then_some(vz_options.block_size_mib),
                recommendation,
            }
        }
        ArchiveFormat::Zip | ArchiveFormat::SevenZ => {
            let policy = if options.auto_best {
                CompressionPolicy::AutoBest
            } else {
                CompressionPolicy::Standard
            };
            let report = create_archive_with_policy(format, &options.inputs, &destination, policy)?;
            CreatedArchive {
                format,
                path: destination,
                algorithm: report.algorithm,
                entry_count: report.entry_count,
                archive_size: report.archive_size,
                block_size_mib: None,
                recommendation: None,
            }
        }
        ArchiveFormat::Rar => {
            return Err(CliError::usage("RAR 仅支持读取和解压，不能作为输出格式"));
        }
    };

    print_created_archive(&created, options.json, out)
}

fn parse_create_options(args: &[OsString]) -> CliResult<CreateOptions> {
    let mut options = CreateOptions::default();
    let mut iter = args.iter();
    let mut positional_only = false;

    while let Some(arg) = iter.next() {
        if positional_only {
            options.inputs.push(PathBuf::from(arg));
            continue;
        }
        if arg == "--" {
            positional_only = true;
            continue;
        }
        if let Some((flag, value)) = split_inline_option(arg) {
            if apply_create_value_option(&mut options, flag, OsStr::new(value))? {
                continue;
            }
            return Err(CliError::usage(format!("未知选项：{flag}")));
        }

        let Some(text) = arg.to_str() else {
            options.inputs.push(PathBuf::from(arg));
            continue;
        };
        match text {
            "--auto-best" => options.auto_best = true,
            "--json" => options.json = true,
            "--auto-block-size" => {
                options.auto_block_size = true;
                options.vz_option_used = true;
            }
            "--no-blocks" => {
                options.vz.block_enabled = false;
                options.vz_option_used = true;
            }
            "--no-filters" => {
                options.vz.bcj2_auto = false;
                options.vz.delta_auto = false;
                options.vz_option_used = true;
            }
            "--no-extension-sort" => {
                options.vz.extension_sort = false;
                options.vz_option_used = true;
            }
            "--no-bt4" => {
                options.vz.bt4 = false;
                options.vz_option_used = true;
            }
            "-o" | "--output" | "-f" | "--format" | "--vz-preset" | "--block-size"
            | "--solid-size" | "--dictionary" | "--level" | "--threads" | "--memory"
            | "--archive-codec" | "--codec" => {
                let value = next_value(&mut iter, text)?;
                apply_create_value_option(&mut options, text, value)?;
            }
            _ if text.starts_with('-') => {
                return Err(CliError::usage(format!("未知选项：{text}")));
            }
            _ => options.inputs.push(PathBuf::from(arg)),
        }
    }

    Ok(options)
}

fn apply_create_value_option(
    options: &mut CreateOptions,
    option: &str,
    value: &OsStr,
) -> CliResult<bool> {
    if value.is_empty() {
        return Err(CliError::usage(format!("{option} 的数值不能为空")));
    }
    match option {
        "-o" | "--output" => {
            options.output = Some(PathBuf::from(value));
        }
        "-f" | "--format" => {
            options.format = parse_format_arg(value)?;
        }
        "--vz-preset" => {
            options.vz.search_preset = parse_vz_preset(value)?;
            options.vz_option_used = true;
        }
        "--block-size" => {
            options.vz.block_size_mib = parse_number(value, option)?;
            options.vz_option_used = true;
        }
        "--solid-size" => {
            options.vz.solid_data_size_mib = parse_number(value, option)?;
            options.vz_option_used = true;
        }
        "--dictionary" => {
            options.vz.dictionary_size_mib = parse_number(value, option)?;
            options.vz_option_used = true;
        }
        "--level" => {
            options.vz.compression_level = parse_number(value, option)?;
            options.vz_option_used = true;
        }
        "--threads" => {
            options.vz.threads = parse_number(value, option)?;
            options.vz_option_used = true;
        }
        "--memory" => {
            options.vz.memory_mib = parse_number(value, option)?;
            options.vz_option_used = true;
        }
        "--archive-codec" | "--codec" => {
            options.vz.archive_codec = parse_archive_codec(value)?;
            options.vz_option_used = true;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn resolve_create_target(options: &CreateOptions) -> CliResult<(ArchiveFormat, PathBuf)> {
    let format = match (options.format, options.output.as_ref()) {
        (Some(format), _) => format,
        (None, Some(output)) => infer_format_from_path(output)?,
        (None, None) => {
            return Err(CliError::usage(
                "未指定 --output 时，请使用 --format zip|7z|vz 指定格式",
            ));
        }
    };
    let destination = match &options.output {
        Some(output) => output.clone(),
        None => inferred_output_path(&options.inputs, format)?,
    };
    Ok((format, destination))
}

fn infer_format_from_path(path: &Path) -> CliResult<ArchiveFormat> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("zip") => Ok(ArchiveFormat::Zip),
        Some("7z") => Ok(ArchiveFormat::SevenZ),
        Some("vz") => Ok(ArchiveFormat::Vz),
        Some("rar") => Err(CliError::usage("RAR 仅支持读取和解压，不能作为输出格式")),
        Some(other) => Err(CliError::usage(format!(
            "不支持的输出扩展名 .{other}，请使用 --format zip|7z|vz"
        ))),
        None => Err(CliError::usage(
            "无法从输出路径判断格式，请使用 --format zip|7z|vz",
        )),
    }
}

fn inferred_output_path(inputs: &[PathBuf], format: ArchiveFormat) -> CliResult<PathBuf> {
    let (parent, base) = if inputs.len() == 1 {
        let input = &inputs[0];
        let parent = input
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let base = input
            .file_stem()
            .filter(|stem| !stem.is_empty())
            .unwrap_or_else(|| OsStr::new("archive"));
        (parent.to_path_buf(), base.to_os_string())
    } else {
        (std::env::current_dir()?, OsString::from("voidzip-archive"))
    };

    let extension = format.extension();
    let mut first_name = base.clone();
    first_name.push(format!(".{extension}"));
    let first = parent.join(first_name);
    if !first.exists() {
        return Ok(first);
    }
    for index in 2.. {
        let mut name = base.clone();
        name.push(format!(" ({index}).{extension}"));
        let candidate = parent.join(name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    unreachable!("an unused archive name always exists")
}

fn print_created_archive(
    created: &CreatedArchive,
    json_output: bool,
    out: &mut dyn Write,
) -> CliResult<()> {
    if json_output {
        let recommendation = created
            .recommendation
            .as_ref()
            .map(block_size_recommendation_json);
        return write_json(
            out,
            json!({
                "ok": true,
                "command": "create",
                "path": created.path.to_string_lossy(),
                "format": created.format.extension(),
                "algorithm": created.algorithm,
                "entry_count": created.entry_count,
                "archive_size": created.archive_size,
                "block_size_mib": created.block_size_mib,
                "block_size_recommendation": recommendation,
            }),
        );
    }

    write_output(out, format_args!("已创建：{}", created.path.display()))?;
    write_output(out, format_args!("格式：{}", created.format.label()))?;
    write_output(out, format_args!("算法：{}", created.algorithm))?;
    write_output(out, format_args!("条目：{}", created.entry_count))?;
    write_output(
        out,
        format_args!(
            "大小：{} 字节（{}）",
            created.archive_size,
            human_bytes(created.archive_size)
        ),
    )?;
    if let Some(block_size_mib) = created.block_size_mib {
        write_output(out, format_args!("块大小：{block_size_mib} MiB"))?;
    }
    if let Some(recommendation) = &created.recommendation {
        write_output(
            out,
            format_args!(
                "自动选块：{} MiB（筛选 {} 个候选，预计 {} 字节）",
                recommendation.block_size_mib,
                recommendation.compared_candidates,
                recommendation.screened_archive_size
            ),
        )?;
    }
    Ok(())
}

fn run_list(args: &[OsString], out: &mut dyn Write) -> CliResult<()> {
    let (archive, _, json_output) = parse_archive_arguments(args, false)?;
    let summary = open_archive(&archive)?;
    print_archive_summary(&summary, &archive, json_output, out)
}

fn print_archive_summary(
    summary: &ArchiveSummary,
    archive: &Path,
    json_output: bool,
    out: &mut dyn Write,
) -> CliResult<()> {
    if json_output {
        let entries = summary
            .entries
            .iter()
            .map(|entry| {
                json!({
                    "path": entry.path,
                    "size": entry.size,
                    "compressed_size": entry.compressed_size,
                    "is_dir": entry.is_dir,
                    "encrypted": entry.encrypted,
                })
            })
            .collect::<Vec<_>>();
        return write_json(
            out,
            json!({
                "ok": true,
                "command": "list",
                "archive": archive.to_string_lossy(),
                "format": summary.format.extension(),
                "file_name": summary.file_name,
                "archive_size": summary.archive_size,
                "entry_count": summary.entry_count,
                "file_count": summary.file_count,
                "total_size": summary.total_size,
                "compressed_size": summary.compressed_size,
                "compression_ratio": summary.compression_ratio(),
                "entries": entries,
            }),
        );
    }

    write_output(out, format_args!("归档：{}", archive.display()))?;
    write_output(out, format_args!("格式：{}", summary.format.label()))?;
    write_output(
        out,
        format_args!(
            "大小：{} 字节（{}）",
            summary.archive_size,
            human_bytes(summary.archive_size)
        ),
    )?;
    write_output(
        out,
        format_args!(
            "条目：{}（文件 {}，目录 {}）",
            summary.entry_count,
            summary.file_count,
            summary.entry_count.saturating_sub(summary.file_count)
        ),
    )?;
    write_output(
        out,
        format_args!(
            "原始大小：{} 字节（{}）",
            summary.total_size,
            human_bytes(summary.total_size)
        ),
    )?;
    if let Some(compressed_size) = summary.compressed_size {
        write_output(
            out,
            format_args!(
                "压缩后：{} 字节（{}）",
                compressed_size,
                human_bytes(compressed_size)
            ),
        )?;
    }
    if let Some(ratio) = summary.compression_ratio() {
        write_output(out, format_args!("压缩率：{:.2}%", ratio * 100.0))?;
    }
    if summary.entries.is_empty() {
        return Ok(());
    }

    let rows = summary
        .entries
        .iter()
        .map(|entry| {
            let size = human_bytes(entry.size);
            let packed = entry
                .compressed_size
                .map(human_bytes)
                .unwrap_or_else(|| "-".into());
            let kind = if entry.is_dir { "DIR" } else { "FILE" };
            let encrypted = if entry.encrypted { "yes" } else { "no" };
            (size, packed, kind, encrypted, printable_text(&entry.path))
        })
        .collect::<Vec<_>>();
    let size_width = rows
        .iter()
        .map(|row| row.0.len())
        .max()
        .unwrap_or(0)
        .max("SIZE".len());
    let packed_width = rows
        .iter()
        .map(|row| row.1.len())
        .max()
        .unwrap_or(0)
        .max("PACKED".len());
    let kind_width = rows
        .iter()
        .map(|row| row.2.len())
        .max()
        .unwrap_or(0)
        .max("KIND".len());
    let encrypted_width = rows
        .iter()
        .map(|row| row.3.len())
        .max()
        .unwrap_or(0)
        .max("ENC".len());

    write_output(out, format_args!(""))?;
    write_output(
        out,
        format_args!(
            "{:<size_width$}  {:>packed_width$}  {:<kind_width$}  {:<encrypted_width$}  PATH",
            "SIZE", "PACKED", "KIND", "ENC"
        ),
    )?;
    for (size, packed, kind, encrypted, path) in rows {
        write_output(
            out,
            format_args!(
                "{size:<size_width$}  {packed:>packed_width$}  {kind:<kind_width$}  {encrypted:<encrypted_width$}  {path}"
            ),
        )?;
    }
    Ok(())
}

fn run_extract(args: &[OsString], out: &mut dyn Write) -> CliResult<()> {
    let (archive, output, json_output) = parse_archive_arguments(args, true)?;
    let destination = output.unwrap_or_else(|| default_extraction_dir(&archive));
    extract_archive(&archive, &destination)?;

    if json_output {
        return write_json(
            out,
            json!({
                "ok": true,
                "command": "extract",
                "archive": archive.to_string_lossy(),
                "output": destination.to_string_lossy(),
            }),
        );
    }
    write_output(out, format_args!("已解压：{}", destination.display()))
}

fn run_test(args: &[OsString], out: &mut dyn Write) -> CliResult<()> {
    let (archive, _, json_output) = parse_archive_arguments(args, false)?;
    let summary = open_archive(&archive)?;
    test_archive(&archive)?;

    if json_output {
        return write_json(
            out,
            json!({
                "ok": true,
                "command": "test",
                "archive": archive.to_string_lossy(),
                "format": summary.format.extension(),
                "entry_count": summary.entry_count,
                "archive_size": summary.archive_size,
                "total_size": summary.total_size,
            }),
        );
    }
    write_output(out, format_args!("校验通过：{}", archive.display()))?;
    write_output(out, format_args!("格式：{}", summary.format.label()))?;
    write_output(out, format_args!("条目：{}", summary.entry_count))
}

fn parse_archive_arguments(
    args: &[OsString],
    allow_output: bool,
) -> CliResult<(PathBuf, Option<PathBuf>, bool)> {
    let mut archive = None;
    let mut output = None;
    let mut json_output = false;
    let mut positional_only = false;
    let mut iter = args.iter();

    while let Some(arg) = iter.next() {
        if positional_only {
            set_single_archive(&mut archive, arg.as_os_str())?;
            continue;
        }
        if arg == "--" {
            positional_only = true;
            continue;
        }
        if let Some((flag, value)) = split_inline_option(arg) {
            if allow_output && flag == "--output" {
                if value.is_empty() {
                    return Err(CliError::usage("--output 的路径不能为空"));
                }
                output = Some(PathBuf::from(value));
                continue;
            }
            return Err(CliError::usage(format!("未知选项：{flag}")));
        }
        match arg.to_str() {
            Some("--json") => {
                json_output = true;
                continue;
            }
            Some("-o" | "--output") if allow_output => {
                output = Some(PathBuf::from(next_value(&mut iter, "--output")?));
                continue;
            }
            Some(text) if text.starts_with('-') => {
                return Err(CliError::usage(format!("未知选项：{text}")));
            }
            _ => {}
        }
        set_single_archive(&mut archive, arg.as_os_str())?;
    }

    let archive = archive.ok_or_else(|| CliError::usage("缺少压缩包路径"))?;
    Ok((archive, output, json_output))
}

fn default_extraction_dir(archive: &Path) -> PathBuf {
    let parent = archive
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new(""));
    let stem = archive
        .file_stem()
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| OsStr::new("archive"));
    let first = parent.join(stem);
    if !first.exists() {
        return first;
    }
    for index in 2.. {
        let mut name = stem.to_os_string();
        name.push(format!(" ({index})"));
        let candidate = parent.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("an unused extraction directory always exists")
}

fn set_single_archive(archive: &mut Option<PathBuf>, value: &OsStr) -> CliResult<()> {
    if archive.is_some() {
        return Err(CliError::usage("该命令只接受一个压缩包路径"));
    }
    *archive = Some(PathBuf::from(value));
    Ok(())
}

fn next_value<'a>(iter: &mut std::slice::Iter<'a, OsString>, option: &str) -> CliResult<&'a OsStr> {
    iter.next()
        .map(OsString::as_os_str)
        .ok_or_else(|| CliError::usage(format!("{option} 缺少参数")))
}

fn split_inline_option(arg: &OsStr) -> Option<(&str, &str)> {
    let text = arg.to_str()?;
    let (flag, value) = text.split_once('=')?;
    flag.starts_with("--").then_some((flag, value))
}

fn parse_number<T>(value: &OsStr, option: &str) -> CliResult<T>
where
    T: FromStr,
{
    value
        .to_str()
        .and_then(|text| text.parse::<T>().ok())
        .ok_or_else(|| CliError::usage(format!("{option} 需要一个有效整数")))
}

fn parse_format_arg(value: &OsStr) -> CliResult<Option<ArchiveFormat>> {
    let normalized = value
        .to_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| CliError::usage("--format 必须是 auto、zip、7z 或 vz"))?;
    match normalized.as_str() {
        "auto" => Ok(None),
        "zip" => Ok(Some(ArchiveFormat::Zip)),
        "7z" | "sevenz" => Ok(Some(ArchiveFormat::SevenZ)),
        "vz" => Ok(Some(ArchiveFormat::Vz)),
        "rar" => Err(CliError::usage("RAR 仅支持读取和解压，不能作为输出格式")),
        _ => Err(CliError::usage(format!(
            "不支持的格式：{normalized}；请使用 auto、zip、7z 或 vz"
        ))),
    }
}

fn parse_vz_preset(value: &OsStr) -> CliResult<VzSearchPreset> {
    let normalized = value
        .to_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| CliError::usage("--vz-preset 必须是 top2、top4 或 full"))?;
    match normalized.as_str() {
        "top2" | "top-2" => Ok(VzSearchPreset::Top2),
        "top4" | "top-4" => Ok(VzSearchPreset::Top4),
        "full" | "all" => Ok(VzSearchPreset::Full),
        _ => Err(CliError::usage(format!(
            "不支持的 VZ 预设：{normalized}；请使用 top2、top4 或 full"
        ))),
    }
}

fn parse_archive_codec(value: &OsStr) -> CliResult<ArchiveCodec> {
    let normalized = value
        .to_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| CliError::usage("--archive-codec 需要一个算法名称"))?;
    match normalized.as_str() {
        "zstd" | "zstandard" => Ok(ArchiveCodec::Zstd),
        "lzma" => Ok(ArchiveCodec::Lzma),
        "lzma2" => Ok(ArchiveCodec::Lzma2),
        "deflate" => Ok(ArchiveCodec::Deflate),
        "brotli" => Ok(ArchiveCodec::Brotli),
        "lz4" => Ok(ArchiveCodec::Lz4),
        "snappy" => Ok(ArchiveCodec::Snappy),
        "ppmd" => Ok(ArchiveCodec::Ppmd),
        _ => Err(CliError::usage(format!(
            "不支持的 VZ 打包算法：{normalized}"
        ))),
    }
}

fn block_size_recommendation_json(recommendation: &VzBlockSizeRecommendation) -> Value {
    json!({
        "block_size_mib": recommendation.block_size_mib,
        "screened_archive_size": recommendation.screened_archive_size,
        "block_count": recommendation.block_count,
        "codec_table_bytes": recommendation.codec_table_bytes,
        "compared_candidates": recommendation.compared_candidates,
    })
}

fn write_json(out: &mut dyn Write, value: Value) -> CliResult<()> {
    let serialized = serde_json::to_string_pretty(&value)
        .map_err(|error| CliError::runtime(format!("无法序列化 JSON：{error}")))?;
    write_output(out, format_args!("{serialized}"))
}

fn write_output(out: &mut dyn Write, args: std::fmt::Arguments<'_>) -> CliResult<()> {
    out.write_fmt(args).map_err(CliError::Output)?;
    out.write_all(b"\n").map_err(CliError::Output)
}

fn printable_text(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() {
            for escaped in character.escape_default() {
                output.push(escaped);
            }
        } else {
            output.push(character);
        }
    }
    output
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0_usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    fn os_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn invoke(args: &[&str]) -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_writers(&os_args(args), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn path_arg(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn explicit_commands_are_routed_to_cli_only() {
        assert!(is_cli_invocation(&os_args(&["create"])));
        assert!(is_cli_invocation(&os_args(&["--help"])));
        assert!(is_cli_invocation(&os_args(&["--version"])));
        assert!(!is_cli_invocation(&os_args(&["--compress-zip"])));
        assert!(!is_cli_invocation(&os_args(&["C:\\archive.zip"])));

        let (code, stdout, stderr) = invoke(&["--version"]);
        assert_eq!(code, 0);
        assert_eq!(stdout.trim(), format!("voidzip {VERSION}"));
        assert!(stderr.is_empty());

        let (code, stdout, _) = invoke(&["create", "--help"]);
        assert_eq!(code, 0);
        assert!(stdout.contains("--auto-block-size"));
        assert!(stdout.contains("--vz-preset"));
    }

    #[test]
    fn zip_cli_round_trip_emits_machine_readable_json() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("project");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("report.txt"), b"voidzip cli ".repeat(4096)).unwrap();
        fs::write(source.join("nested/data.bin"), vec![7_u8; 8192]).unwrap();
        let archive = temp.path().join("bundle.zip");
        let output = temp.path().join("extracted");

        let (code, stdout, stderr) = invoke(&[
            "create",
            "--json",
            "-o",
            &path_arg(&archive),
            &path_arg(&source),
        ]);
        assert_eq!(code, 0, "stderr: {stderr}");
        let created: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(created["ok"], true);
        assert_eq!(created["format"], "zip");
        assert!(created["archive_size"].as_u64().unwrap() > 0);

        let (code, stdout, stderr) = invoke(&["list", "--json", &path_arg(&archive)]);
        assert_eq!(code, 0, "stderr: {stderr}");
        let listed: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(listed["format"], "zip");
        assert_eq!(listed["file_count"], 2);
        assert!(listed["entries"].as_array().unwrap().iter().any(|entry| {
            entry["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("report.txt"))
        }));

        let (code, stdout, stderr) = invoke(&["test", "--json", &path_arg(&archive)]);
        assert_eq!(code, 0, "stderr: {stderr}");
        let tested: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(tested["ok"], true);
        assert_eq!(tested["format"], "zip");

        let (code, stdout, stderr) = invoke(&[
            "extract",
            "--json",
            "-o",
            &path_arg(&output),
            &path_arg(&archive),
        ]);
        assert_eq!(code, 0, "stderr: {stderr}");
        let extracted: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(extracted["ok"], true);
        assert_eq!(
            fs::read(output.join("project/report.txt")).unwrap(),
            b"voidzip cli ".repeat(4096)
        );
    }

    #[test]
    fn create_infers_archive_name_when_format_is_explicit() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("notes.txt");
        fs::write(&source, b"voidzip inferred output").unwrap();

        let (code, stdout, stderr) =
            invoke(&["create", "--format", "zip", "--json", &path_arg(&source)]);
        assert_eq!(code, 0, "stderr: {stderr}");
        let created: Value = serde_json::from_str(&stdout).unwrap();
        let archive = PathBuf::from(created["path"].as_str().unwrap());
        assert_eq!(archive, temp.path().join("notes.zip"));
        assert!(archive.is_file());
    }

    #[test]
    fn vz_cli_uses_auto_block_size_and_round_trips() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("audio.txt");
        fs::write(&source, b"voidzip vz block selection ".repeat(8192)).unwrap();
        let archive = temp.path().join("optimized.vz");

        let (code, stdout, stderr) = invoke(&[
            "create",
            "--json",
            "-o",
            &path_arg(&archive),
            "--format",
            "vz",
            "--vz-preset",
            "top2",
            "--auto-block-size",
            "--level",
            "1",
            "--dictionary",
            "1",
            "--block-size",
            "1",
            "--solid-size",
            "1",
            "--threads",
            "2",
            "--memory",
            "128",
            &path_arg(&source),
        ]);
        assert_eq!(code, 0, "stderr: {stderr}");
        let created: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(created["format"], "vz");
        assert!(created["block_size_recommendation"].is_object());

        let (code, _, stderr) = invoke(&["test", "--json", &path_arg(&archive)]);
        assert_eq!(code, 0, "stderr: {stderr}");

        let (code, stdout, stderr) = invoke(&["list", "--json", &path_arg(&archive)]);
        assert_eq!(code, 0, "stderr: {stderr}");
        let listed: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(listed["format"], "vz");
        assert!(
            listed["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["path"] == "audio.txt")
        );
    }

    #[test]
    fn auto_best_cli_keeps_json_output_clean() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("auto.txt");
        fs::write(&source, b"voidzip parallel auto best ".repeat(4096)).unwrap();
        let archive = temp.path().join("auto.zip");

        let (code, stdout, stderr) = invoke(&[
            "create",
            "--json",
            "--auto-best",
            "-o",
            &path_arg(&archive),
            &path_arg(&source),
        ]);
        assert_eq!(code, 0, "stderr: {stderr}");
        assert!(stderr.is_empty(), "auto-best wrote to stderr: {stderr}");
        let created: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(created["ok"], true);
        assert_eq!(created["format"], "zip");
        assert!(created["archive_size"].as_u64().unwrap() > 0);
        assert!(crate::archive::test_archive(&archive).is_ok());
    }

    #[test]
    fn sevenz_cli_create_list_and_test_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("payload.txt");
        fs::write(&source, b"sevenz cli payload ".repeat(2048)).unwrap();
        let archive = temp.path().join("payload.7z");

        let (code, _, stderr) = invoke(&[
            "create",
            "--format",
            "7z",
            "-o",
            &path_arg(&archive),
            &path_arg(&source),
        ]);
        assert_eq!(code, 0, "stderr: {stderr}");

        let (code, stdout, stderr) = invoke(&["list", "--json", &path_arg(&archive)]);
        assert_eq!(code, 0, "stderr: {stderr}");
        let listed: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(listed["format"], "7z");
        assert_eq!(listed["file_count"], 1);

        let (code, _, stderr) = invoke(&["test", &path_arg(&archive)]);
        assert_eq!(code, 0, "stderr: {stderr}");
    }

    #[test]
    fn invalid_usage_and_runtime_failures_have_distinct_exit_codes() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("input.txt");
        fs::write(&source, b"input").unwrap();

        let (code, _, stderr) = invoke(&["create"]);
        assert_eq!(code, 2);
        assert!(stderr.contains("至少需要一个输入"));

        let (code, _, stderr) = invoke(&[
            "create",
            "-o",
            &path_arg(&temp.path().join("bad.vz")),
            "--auto-best",
            &path_arg(&source),
        ]);
        assert_eq!(code, 2);
        assert!(stderr.contains("--auto-best"));

        let (code, _, stderr) = invoke(&[
            "create",
            "-o",
            &path_arg(&temp.path().join("bad.rar")),
            &path_arg(&source),
        ]);
        assert_eq!(code, 2);
        assert!(stderr.contains("RAR"));

        let missing = temp.path().join("missing.zip");
        let (code, _, stderr) = invoke(&["test", &path_arg(&missing)]);
        assert_eq!(code, 1);
        assert!(!stderr.is_empty());
    }

    #[test]
    fn default_extraction_directory_avoids_existing_names() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("demo.zip");
        fs::create_dir_all(temp.path().join("demo")).unwrap();
        assert_eq!(
            default_extraction_dir(&archive),
            temp.path().join("demo (2)")
        );
    }

    #[test]
    fn detection_is_available_for_archive_summaries() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("sample.zip");
        let source = temp.path().join("sample.txt");
        fs::write(&source, b"sample").unwrap();
        create_archive_with_policy(
            ArchiveFormat::Zip,
            &[source],
            &archive,
            CompressionPolicy::Standard,
        )
        .unwrap();
        assert_eq!(
            crate::archive::detect_format(&archive).unwrap(),
            ArchiveFormat::Zip
        );
    }
}
