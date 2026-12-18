//! VoidZip desktop application.

#![forbid(unsafe_code)]

mod app_settings;
mod shell_menu;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use rune::tok;
use rune::{
    App, AppSpec, Color, Cursor, Cx, Direction, El, FileDialogOptions, Icon, Key, KeyEvent,
    ScrollSpec, TextStyle, Tx, Waker, col, el, icon, oklch, oklcha, row, text,
};
use voidzip::archive::{
    ArchiveFormat, ArchiveSummary, BLOCK_SIZE_PRESETS, BROTLI_LGWIN_PRESETS, CompressionPolicy,
    DELTA_DISTANCE_PRESETS, DICTIONARY_SIZE_PRESETS, MEMORY_PRESETS, SOLID_SIZE_PRESETS,
    SUPPORTED_OPEN_EXTENSIONS, THREAD_PRESETS, VzBlockSizeRecommendation, VzOptions,
    ZSTD_WINDOW_LOG_PRESETS, copy_file_atomically, create_archive_with_policy, create_vz_archive,
    extract_archive, is_supported_archive, open_archive, recommend_vz_block_size,
};
use voidzip::cli;
use voidzip::i18n::{self, Language};
use voidzip::{tr, trf};

const WINDOW_SIZE: (f32, f32) = (1180.0, 780.0);
const SIDE_PANEL_WIDTH: f32 = 286.0;
const DROP_ZONE_WIDTH: f32 = 392.0;
const PANEL_CORNERS: [f32; 4] = [16.0, 5.0, 16.0, 5.0];

static ARROW_DOWN_ICON: Icon = Icon {
    name: "arrow-down",
    view: 16.0,
    body: r#"<path d="M8 2.75V12.1M4.45 8.65L8 12.1L11.55 8.65" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

static CLOSE_ICON: Icon = Icon {
    name: "close",
    view: 16.0,
    body: r#"<path d="M4 4L12 12M12 4L4 12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

static PLUS_ICON: Icon = Icon {
    name: "plus",
    view: 16.0,
    body: r#"<path d="M8 3V13M3 8H13" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

static ALERT_ICON: Icon = Icon {
    name: "alert",
    view: 16.0,
    body: r#"<path d="M8 2.25L14 13.25H2L8 2.25Z" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round"/><path d="M8 6V9.5M8 11.65V11.7" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

#[cfg(target_os = "windows")]
const SANS_FAMILIES: &str =
    "Bahnschrift, Segoe UI, Microsoft YaHei UI, Nirmala UI, Noto Sans Arabic";
#[cfg(target_os = "macos")]
const SANS_FAMILIES: &str =
    "SF Pro Text, PingFang SC, Geeza Pro, Kohinoor Bangla, Devanagari Sangam MN";
#[cfg(all(unix, not(target_os = "macos")))]
const SANS_FAMILIES: &str =
    "Noto Sans, Noto Sans CJK SC, Noto Sans Arabic, Noto Sans Bengali, Noto Sans Devanagari";

#[cfg(target_os = "windows")]
const MONO_FAMILIES: &str = "Cascadia Mono, Consolas";
#[cfg(target_os = "macos")]
const MONO_FAMILIES: &str = "SF Mono, Menlo";
#[cfg(all(unix, not(target_os = "macos")))]
const MONO_FAMILIES: &str = "Noto Sans Mono, monospace";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Browse,
    Create,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsTab {
    General,
    ShellMenu,
    Vz,
}

#[derive(Clone, Debug)]
struct Message {
    text: String,
    tone: MessageTone,
}

#[derive(Clone, Copy, Debug)]
enum MessageTone {
    Info,
    Success,
    Error,
}

impl Message {
    fn info(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: MessageTone::Info,
        }
    }

    fn success(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: MessageTone::Success,
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: MessageTone::Error,
        }
    }
}

struct AppState {
    screen: Screen,
    archive_path: Option<PathBuf>,
    summary: Option<ArchiveSummary>,
    create_inputs: Vec<PathBuf>,
    create_format: ArchiveFormat,
    auto_compress: bool,
    vz_options: VzOptions,
    vz_options_saved: VzOptions,
    vz_block_size_note: Option<String>,
    language: Language,
    settings_tab: SettingsTab,
    shell_menu_config: shell_menu::ShellMenuConfig,
    shell_menu_saved: shell_menu::ShellMenuConfig,
    busy: bool,
    task_label: Option<String>,
    spinner_step: u64,
    message: Option<Message>,
    last_output: Option<PathBuf>,
    drop_active: bool,
    events_tx: Sender<TaskEvent>,
    events_rx: Receiver<TaskEvent>,
    waker: Option<Waker>,
    pending_task: Option<Task>,
}

impl AppState {
    fn new() -> Self {
        let (events_tx, events_rx) = mpsc::channel();
        let shell_menu_config = shell_menu::load_current_user();
        let vz_options = app_settings::load_vz_options();
        let language = app_settings::load_language();
        i18n::set_active(language);
        Self {
            screen: Screen::Browse,
            archive_path: None,
            summary: None,
            create_inputs: Vec::new(),
            create_format: ArchiveFormat::Zip,
            auto_compress: false,
            vz_options,
            vz_options_saved: vz_options,
            vz_block_size_note: None,
            language,
            settings_tab: SettingsTab::ShellMenu,
            shell_menu_config,
            shell_menu_saved: shell_menu_config,
            busy: false,
            task_label: None,
            spinner_step: 0,
            message: None,
            last_output: None,
            drop_active: false,
            events_tx,
            events_rx,
            waker: None,
            pending_task: None,
        }
    }

    fn set_language(&mut self, language: Language) {
        if self.language == language {
            return;
        }
        self.language = language;
        i18n::set_active(language);
        self.message = Some(match app_settings::save_language(language) {
            Ok(()) => Message::success(i18n::t(language, "界面语言已更新并保存")),
            Err(error) => Message::error(i18n::format(
                language,
                "语言已切换，但保存失败：{error}",
                &[("error", error)],
            )),
        });
    }

    fn start_task(&mut self, task: Task) {
        if self.busy {
            return;
        }
        let language = self.language;
        self.busy = true;
        self.task_label = Some(task.label(language).to_owned());
        self.spinner_step = 0;
        self.message = None;
        self.last_output = None;

        let sender = self.events_tx.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_task(task, language)))
                    .unwrap_or_else(|_| {
                        Err(i18n::t(language, "后台任务异常终止，请重试").to_owned())
                    });
            let _ = sender.send(TaskEvent { result });
            if let Some(waker) = waker {
                waker();
            }
        });
    }

    fn open_path(&mut self, path: PathBuf) {
        self.start_task(Task::Open(path));
    }

    fn add_inputs(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut added = 0_usize;
        for path in paths {
            if path.exists() && !self.create_inputs.iter().any(|existing| existing == &path) {
                self.create_inputs.push(path);
                added += 1;
            }
        }
        if added > 0 {
            self.screen = Screen::Create;
            self.vz_block_size_note = None;
            self.message = Some(Message::info(i18n::format(
                self.language,
                "已添加 {count} 个项目",
                &[("count", added.to_string())],
            )));
        }
    }

    fn handle_drop(&mut self, files: &[PathBuf]) {
        self.drop_active = false;
        if files.len() == 1 && is_supported_archive(&files[0]) {
            self.open_path(files[0].clone());
        } else {
            self.add_inputs(files.iter().cloned());
        }
    }

    fn apply_outcome(&mut self, result: Result<TaskOutcome, String>) {
        self.busy = false;
        self.task_label = None;
        match result {
            Ok(TaskOutcome::Opened { path, summary }) => {
                self.archive_path = Some(path);
                self.summary = Some(summary);
                self.screen = Screen::Browse;
                self.last_output = None;
                self.message = Some(Message::success(i18n::t(self.language, "压缩包已载入")));
            }
            Ok(TaskOutcome::Created {
                path,
                summary,
                algorithm,
            }) => {
                self.archive_path = Some(path.clone());
                self.summary = Some(summary);
                self.screen = Screen::Browse;
                self.message = Some(Message::success(i18n::format(
                    self.language,
                    "已用 {algorithm} 创建：{name}",
                    &[("algorithm", algorithm), ("name", display_name(&path))],
                )));
                self.last_output = Some(path);
            }
            Ok(TaskOutcome::Extracted { path }) => {
                self.message = Some(Message::success(i18n::format(
                    self.language,
                    "已解压到 {path}",
                    &[("path", path.display().to_string())],
                )));
                self.last_output = Some(path);
            }
            Ok(TaskOutcome::VzBlockSizeRecommended { recommendation }) => {
                self.vz_options.block_enabled = true;
                self.vz_options.block_size_mib = recommendation.block_size_mib;
                self.vz_block_size_note = Some(i18n::format(
                    self.language,
                    "并行筛选 {candidates} 个候选 · {blocks} 块 · 3-bit 算法表 {table_bytes} B",
                    &[
                        ("candidates", recommendation.compared_candidates.to_string()),
                        ("blocks", recommendation.block_count.to_string()),
                        ("table_bytes", recommendation.codec_table_bytes.to_string()),
                    ],
                ));
                self.message = Some(Message::success(i18n::format(
                    self.language,
                    "自动块大小：{size} MiB（筛选 {candidates} 个候选，代理体积 {archive_size}，算法表 {table_bytes} B）",
                    &[
                        ("size", recommendation.block_size_mib.to_string()),
                        ("candidates", recommendation.compared_candidates.to_string()),
                        (
                            "archive_size",
                            format_bytes(recommendation.screened_archive_size),
                        ),
                        ("table_bytes", recommendation.codec_table_bytes.to_string()),
                    ],
                )));
            }
            Err(error) => {
                self.message = Some(Message::error(error));
            }
        }
    }

    fn extract_to(&mut self, parent: PathBuf) {
        let Some(archive) = self.archive_path.clone() else {
            self.message = Some(Message::error(i18n::t(self.language, "请先打开一个压缩包")));
            return;
        };
        let destination = unique_extraction_dir(&parent, &archive);
        self.start_task(Task::Extract {
            archive,
            destination,
        });
    }

    fn extract_beside_archive(&mut self) {
        let Some(archive) = self.archive_path.clone() else {
            self.message = Some(Message::error(i18n::t(self.language, "请先打开一个压缩包")));
            return;
        };
        let parent = archive
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_owned();
        self.extract_to(parent);
    }
}

struct TaskEvent {
    result: Result<TaskOutcome, String>,
}

enum TaskOutcome {
    Opened {
        path: PathBuf,
        summary: ArchiveSummary,
    },
    Created {
        path: PathBuf,
        summary: ArchiveSummary,
        algorithm: String,
    },
    Extracted {
        path: PathBuf,
    },
    VzBlockSizeRecommended {
        recommendation: VzBlockSizeRecommendation,
    },
}

enum Task {
    Open(PathBuf),
    Create {
        format: ArchiveFormat,
        inputs: Vec<PathBuf>,
        destination: PathBuf,
        policy: CompressionPolicy,
    },
    CreateVz {
        inputs: Vec<PathBuf>,
        destination: PathBuf,
        options: VzOptions,
    },
    RecommendVzBlockSize {
        inputs: Vec<PathBuf>,
        options: VzOptions,
    },
    Extract {
        archive: PathBuf,
        destination: PathBuf,
    },
    CreateMinimum {
        inputs: Vec<PathBuf>,
        parent: PathBuf,
        base_name: String,
        vz_options: VzOptions,
    },
}

impl Task {
    fn label(&self, language: Language) -> &'static str {
        match self {
            Self::Open(_) => i18n::t(language, "正在读取压缩包"),
            Self::Create { .. } => i18n::t(language, "正在创建压缩包"),
            Self::CreateVz { .. } => i18n::t(language, "正在创建 VZ 压缩包"),
            Self::RecommendVzBlockSize { .. } => i18n::t(language, "正在计算 VZ 最佳块大小"),
            Self::Extract { .. } => i18n::t(language, "正在解压文件"),
            Self::CreateMinimum { .. } => i18n::t(language, "正在比较 ZIP / 7Z / VZ 体积"),
        }
    }
}

fn run_task(task: Task, language: Language) -> Result<TaskOutcome, String> {
    match task {
        Task::Open(path) => {
            let summary = open_archive(&path).map_err(|error| error.to_string())?;
            Ok(TaskOutcome::Opened { path, summary })
        }
        Task::Create {
            format,
            inputs,
            destination,
            policy,
        } => {
            let report = create_archive_with_policy(format, &inputs, &destination, policy)
                .map_err(|error| error.to_string())?;
            let summary = open_archive(&destination).map_err(|error| error.to_string())?;
            Ok(TaskOutcome::Created {
                path: destination,
                summary,
                algorithm: report.algorithm,
            })
        }
        Task::CreateVz {
            inputs,
            destination,
            options,
        } => {
            let report = create_vz_archive(&inputs, &destination, &options)
                .map_err(|error| error.to_string())?;
            let summary = open_archive(&destination).map_err(|error| error.to_string())?;
            Ok(TaskOutcome::Created {
                path: destination,
                summary,
                algorithm: report.algorithm,
            })
        }
        Task::RecommendVzBlockSize { inputs, options } => {
            let recommendation =
                recommend_vz_block_size(&inputs, &options).map_err(|error| error.to_string())?;
            Ok(TaskOutcome::VzBlockSizeRecommended { recommendation })
        }
        Task::Extract {
            archive,
            destination,
        } => {
            extract_archive(&archive, &destination).map_err(|error| error.to_string())?;
            Ok(TaskOutcome::Extracted { path: destination })
        }
        Task::CreateMinimum {
            inputs,
            parent,
            base_name,
            vz_options,
        } => create_minimum_archive(&inputs, &parent, &base_name, &vz_options, language),
    }
}

fn create_minimum_archive(
    inputs: &[PathBuf],
    parent: &Path,
    base_name: &str,
    vz_options: &VzOptions,
    language: Language,
) -> Result<TaskOutcome, String> {
    let temp_dir = tempfile::Builder::new()
        .prefix(".voidzip-min-")
        .tempdir_in(parent)
        .map_err(|error| error.to_string())?;
    let zip_path = temp_dir.path().join("candidate.zip");
    let sevenz_path = temp_dir.path().join("candidate.7z");
    let vz_path = temp_dir.path().join("candidate.vz");
    let (zip_result, sevenz_result, vz_result) = std::thread::scope(|scope| {
        let zip = scope.spawn(|| {
            create_archive_with_policy(
                ArchiveFormat::Zip,
                inputs,
                &zip_path,
                CompressionPolicy::AutoBest,
            )
            .map_err(|error| error.to_string())
        });
        let sevenz = scope.spawn(|| {
            create_archive_with_policy(
                ArchiveFormat::SevenZ,
                inputs,
                &sevenz_path,
                CompressionPolicy::AutoBest,
            )
            .map_err(|error| error.to_string())
        });
        let vz = scope.spawn(|| {
            create_vz_archive(inputs, &vz_path, vz_options).map_err(|error| error.to_string())
        });
        (
            zip.join()
                .unwrap_or_else(|_| Err(i18n::t(language, "ZIP 压缩线程异常终止").to_owned())),
            sevenz
                .join()
                .unwrap_or_else(|_| Err(i18n::t(language, "7Z 压缩线程异常终止").to_owned())),
            vz.join()
                .unwrap_or_else(|_| Err(i18n::t(language, "VZ 压缩线程异常终止").to_owned())),
        )
    });

    let mut candidates: Vec<(ArchiveFormat, &Path, String, u64)> = Vec::new();
    if let Ok(report) = zip_result
        && let Ok(metadata) = zip_path.metadata()
    {
        candidates.push((
            ArchiveFormat::Zip,
            &zip_path,
            format!("{} · {}", ArchiveFormat::Zip.label(), report.algorithm),
            metadata.len(),
        ));
    }
    if let Ok(report) = sevenz_result
        && let Ok(metadata) = sevenz_path.metadata()
    {
        candidates.push((
            ArchiveFormat::SevenZ,
            &sevenz_path,
            format!("{} · {}", ArchiveFormat::SevenZ.label(), report.algorithm),
            metadata.len(),
        ));
    }
    if let Ok(report) = vz_result
        && let Ok(metadata) = vz_path.metadata()
    {
        candidates.push((
            ArchiveFormat::Vz,
            &vz_path,
            report.algorithm,
            metadata.len(),
        ));
    }

    let (format, source, algorithm, _) = candidates
        .into_iter()
        .min_by_key(|(_, _, _, size)| *size)
        .ok_or_else(|| i18n::t(language, "ZIP、7Z 与 VZ 均无法完成压缩").to_owned())?;
    let destination = unique_archive_path(parent, base_name, format);
    copy_file_atomically(source, &destination).map_err(|error| error.to_string())?;
    let summary = open_archive(&destination).map_err(|error| error.to_string())?;
    Ok(TaskOutcome::Created {
        path: destination,
        summary,
        algorithm,
    })
}
fn setup(state: &mut AppState, waker: Waker) {
    state.waker = Some(waker);
    if let Some(task) = state.pending_task.take() {
        state.start_task(task);
    }
}

fn poll(state: &mut AppState, clock: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Ok(event) = state.events_rx.try_recv() {
        state.apply_outcome(event.result);
        changed = true;
    }

    if state.busy {
        let step = (clock * 4.0).floor() as u64;
        if step != state.spinner_step {
            state.spinner_step = step;
            changed = true;
        }
        tx.wake_after(Duration::from_millis(120));
    }
    changed
}

fn on_key(state: &mut AppState, event: &KeyEvent, tx: &mut Tx) -> bool {
    if !event.mods.cmd {
        return false;
    }
    match &event.key {
        Key::Text(value) if value.eq_ignore_ascii_case("o") => {
            pick_archive(state, tx);
            true
        }
        Key::Text(value) if value.eq_ignore_ascii_case("n") => {
            state.screen = Screen::Create;
            true
        }
        _ => false,
    }
}

fn pick_archive(state: &mut AppState, tx: &mut Tx) {
    let language = state.language;
    let options = FileDialogOptions {
        title: i18n::t(language, "打开压缩包").into(),
        confirm_label: Some(i18n::t(language, "打开").into()),
        ..Default::default()
    }
    .filter(i18n::t(language, "压缩包"), SUPPORTED_OPEN_EXTENSIONS);
    tx.open_file(options, |state: &mut AppState, result, _| match result {
        Ok(Some(path)) => state.open_path(path),
        Ok(None) => {}
        Err(error) => {
            state.message = Some(Message::error(i18n::format(
                state.language,
                "无法打开文件选择器：{error}",
                &[("error", error.to_string())],
            )))
        }
    });
}

fn pick_create_files(state: &mut AppState, tx: &mut Tx) {
    let language = state.language;
    let options = FileDialogOptions {
        title: i18n::t(language, "添加文件").into(),
        confirm_label: Some(i18n::t(language, "添加").into()),
        ..Default::default()
    };
    tx.open_files(options, |state: &mut AppState, result, _| match result {
        Ok(Some(paths)) => state.add_inputs(paths),
        Ok(None) => {}
        Err(error) => {
            state.message = Some(Message::error(i18n::format(
                state.language,
                "无法选择文件：{error}",
                &[("error", error.to_string())],
            )))
        }
    });
}

fn pick_create_folder(state: &mut AppState, tx: &mut Tx) {
    let language = state.language;
    let options = FileDialogOptions {
        title: i18n::t(language, "添加文件夹").into(),
        confirm_label: Some(i18n::t(language, "添加").into()),
        ..Default::default()
    };
    tx.open_folder(options, |state: &mut AppState, result, _| match result {
        Ok(Some(path)) => state.add_inputs([path]),
        Ok(None) => {}
        Err(error) => {
            state.message = Some(Message::error(i18n::format(
                state.language,
                "无法选择文件夹：{error}",
                &[("error", error.to_string())],
            )))
        }
    });
}

fn pick_extract_folder(state: &mut AppState, tx: &mut Tx) {
    let language = state.language;
    let options = FileDialogOptions {
        title: i18n::t(language, "选择解压位置").into(),
        confirm_label: Some(i18n::t(language, "选择").into()),
        ..Default::default()
    };
    tx.open_folder(options, |state: &mut AppState, result, _| match result {
        Ok(Some(path)) => state.extract_to(path),
        Ok(None) => {}
        Err(error) => {
            state.message = Some(Message::error(i18n::format(
                state.language,
                "无法选择文件夹：{error}",
                &[("error", error.to_string())],
            )))
        }
    });
}

fn save_new_archive(state: &mut AppState, tx: &mut Tx) {
    if state.create_inputs.is_empty() || state.busy {
        return;
    }
    let format = state.create_format;
    if !format.can_create() {
        state.message = Some(Message::error(tr!("该格式当前仅支持读取")));
        return;
    }

    let base_name = state
        .create_inputs
        .first()
        .and_then(|path| path.file_stem().or_else(|| path.file_name()))
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "archive".into());
    let file_name = format!("{base_name}.{}", format.extension());
    let options = FileDialogOptions {
        title: i18n::t(state.language, "保存压缩包").into(),
        file_name: Some(file_name),
        confirm_label: Some(i18n::t(state.language, "创建").into()),
        name_field_label: Some(i18n::t(state.language, "文件名：").into()),
        ..Default::default()
    }
    .filter(format.label(), &[format.extension()]);
    let inputs = state.create_inputs.clone();
    let policy = if state.auto_compress {
        CompressionPolicy::AutoBest
    } else {
        CompressionPolicy::Standard
    };
    let vz_options = state.vz_options.normalized();

    tx.save_file(
        options,
        move |state: &mut AppState, result, _| match result {
            Ok(Some(path)) => {
                let destination = ensure_extension(path, format);
                let task = if format == ArchiveFormat::Vz {
                    Task::CreateVz {
                        inputs: inputs.clone(),
                        destination,
                        options: vz_options,
                    }
                } else {
                    Task::Create {
                        format,
                        inputs: inputs.clone(),
                        destination,
                        policy,
                    }
                };
                state.start_task(task);
            }
            Ok(None) => {}
            Err(error) => {
                state.message = Some(Message::error(i18n::format(
                    state.language,
                    "无法打开保存对话框：{error}",
                    &[("error", error.to_string())],
                )))
            }
        },
    );
}

fn ensure_extension(mut path: PathBuf, format: ArchiveFormat) -> PathBuf {
    let expected = format.extension();
    let matches = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(expected));
    if !matches {
        path.set_extension(expected);
    }
    path
}

fn unique_extraction_dir(parent: &Path, archive: &Path) -> PathBuf {
    let stem = archive
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "archive".into());
    let first = parent.join(&stem);
    if !first.exists() {
        return first;
    }
    for index in 2.. {
        let candidate = parent.join(format!("{stem} ({index})"));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("an unused extraction directory always exists")
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn format_bytes(bytes: u64) -> String {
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

fn percent_text(numerator: u64, denominator: u64) -> String {
    if denominator == 0 {
        return "0%".into();
    }
    format!("{:.0}%", numerator as f64 / denominator as f64 * 100.0)
}

fn small_text(value: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
    text(value.into())
        .font(TextStyle::new(size, weight))
        .color(color)
}

#[derive(Clone, Copy)]
struct Palette {
    bg: Color,
    surface: Color,
    panel: Color,
    panel_alt: Color,
    line: Color,
    line_strong: Color,
    text: Color,
    text_soft: Color,
    text_muted: Color,
    accent: Color,
    accent_text: Color,
    success: Color,
    danger: Color,
}

fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            bg: oklch(0.135, 0.006, 255.0),
            surface: oklch(0.172, 0.007, 255.0),
            panel: oklch(0.198, 0.008, 255.0),
            panel_alt: oklch(0.225, 0.009, 255.0),
            line: oklcha(1.0, 0.0, 0.0, 0.065),
            line_strong: oklcha(1.0, 0.0, 0.0, 0.12),
            text: oklch(0.945, 0.003, 255.0),
            text_soft: oklch(0.76, 0.006, 255.0),
            text_muted: oklch(0.65, 0.007, 255.0),
            accent: oklch(0.76, 0.135, 68.0),
            accent_text: oklch(0.19, 0.012, 60.0),
            success: oklch(0.74, 0.105, 150.0),
            danger: oklch(0.68, 0.15, 26.0),
        }
    } else {
        Palette {
            bg: oklch(0.952, 0.005, 255.0),
            surface: oklch(0.985, 0.002, 255.0),
            panel: oklch(0.968, 0.004, 255.0),
            panel_alt: oklch(0.935, 0.006, 255.0),
            line: oklcha(0.2, 0.01, 255.0, 0.12),
            line_strong: oklcha(0.2, 0.01, 255.0, 0.2),
            text: oklch(0.22, 0.008, 255.0),
            text_soft: oklch(0.43, 0.01, 255.0),
            text_muted: oklch(0.50, 0.009, 255.0),
            accent: oklch(0.55, 0.14, 62.0),
            accent_text: Color::WHITE,
            success: oklch(0.49, 0.11, 150.0),
            danger: oklch(0.54, 0.16, 26.0),
        }
    }
}

fn display_style(size: f32) -> TextStyle {
    TextStyle::new(size, 760.0).tracking(-1.1).lh(size * 1.04)
}

fn heading_style(size: f32) -> TextStyle {
    TextStyle::new(size, 680.0).tracking(-0.45).lh(size * 1.12)
}

fn micro_style() -> TextStyle {
    TextStyle::new(9.5, 650.0).tracking(0.72)
}

fn mono_style(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).tracking(-0.15).mono()
}

fn display_text(value: impl Into<String>, size: f32, color: Color) -> El {
    text(value.into()).font(display_style(size)).color(color)
}

fn heading_text(value: impl Into<String>, size: f32, color: Color) -> El {
    text(value.into()).font(heading_style(size)).color(color)
}

fn micro_text(value: impl Into<String>, color: Color) -> El {
    text(value.into()).font(micro_style()).color(color)
}

fn mono_text(value: impl Into<String>, size: f32, weight: f32, color: Color) -> El {
    text(value.into())
        .font(mono_style(size, weight))
        .color(color)
}

fn divider(dark: bool) -> El {
    let p = palette(dark);
    el().w_full().h(1.0).fill(p.line)
}

#[derive(Clone, Copy)]
enum ButtonKind {
    Primary,
    Secondary,
    Quiet,
}

fn action_button<F>(
    key: impl Into<String>,
    label: impl Into<String>,
    dark: bool,
    disabled: bool,
    kind: ButtonKind,
    on_press: F,
) -> El
where
    F: Fn(&mut AppState, &mut Tx) + 'static,
{
    let key = key.into();
    let label = label.into();
    let p = palette(dark);
    let (fill, text_color, border, hover, press, hover_border, padding) = match kind {
        ButtonKind::Primary => (
            if disabled {
                p.accent.alpha(0.34)
            } else {
                p.accent
            },
            if disabled {
                p.text_muted
            } else {
                p.accent_text
            },
            p.accent.alpha(0.6),
            Color::WHITE.alpha(0.12),
            Color::BLACK.alpha(0.12),
            p.accent,
            15.0,
        ),
        ButtonKind::Secondary => (
            Color::TRANSPARENT,
            if disabled { p.text_muted } else { p.text },
            p.line_strong,
            p.text.alpha(0.045),
            p.text.alpha(0.08),
            p.accent.alpha(0.46),
            14.0,
        ),
        ButtonKind::Quiet => (
            Color::TRANSPARENT,
            if disabled { p.text_muted } else { p.text_soft },
            Color::TRANSPARENT,
            p.text.alpha(0.04),
            p.text.alpha(0.075),
            Color::TRANSPARENT,
            8.0,
        ),
    };

    el().key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .h(36.0)
        .px(padding)
        .items_center()
        .justify_center()
        .radius(8.0)
        .fill(fill)
        .hover(hover)
        .press(press)
        .border(
            if matches!(kind, ButtonKind::Primary) || matches!(kind, ButtonKind::Secondary) {
                1.0
            } else {
                0.0
            },
            border,
        )
        .hover_border(hover_border)
        .focus_ring(1.5, 3.0, p.accent.alpha(0.62))
        .motion(tok::motion::SNAPPY)
        .press_offset(0.0, 1.0)
        .disabled(disabled)
        .child(
            text(label)
                .font(TextStyle::new(12.0, 640.0).tracking(0.05))
                .color(text_color),
        )
        .on_press(on_press)
}

fn primary_button<F>(
    key: impl Into<String>,
    label: impl Into<String>,
    dark: bool,
    disabled: bool,
    on_press: F,
) -> El
where
    F: Fn(&mut AppState, &mut Tx) + 'static,
{
    action_button(key, label, dark, disabled, ButtonKind::Primary, on_press)
}

fn secondary_button<F>(
    key: impl Into<String>,
    label: impl Into<String>,
    dark: bool,
    disabled: bool,
    on_press: F,
) -> El
where
    F: Fn(&mut AppState, &mut Tx) + 'static,
{
    action_button(key, label, dark, disabled, ButtonKind::Secondary, on_press)
}

fn quiet_button<F>(
    key: impl Into<String>,
    label: impl Into<String>,
    dark: bool,
    disabled: bool,
    on_press: F,
) -> El
where
    F: Fn(&mut AppState, &mut Tx) + 'static,
{
    action_button(key, label, dark, disabled, ButtonKind::Quiet, on_press)
}

fn badge(label: impl Into<String>, color: Color, _dark: bool) -> El {
    row()
        .items_center()
        .justify_center()
        .h(20.0)
        .px(7.0)
        .radius(3.0)
        .fill(color.alpha(0.11))
        .border(1.0, color.alpha(0.26))
        .child(micro_text(label, color))
}

fn panel_heading(
    title: impl Into<String>,
    badge_label: impl Into<String>,
    badge_color: Color,
    dark: bool,
) -> El {
    let p = palette(dark);
    row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(
            heading_text(title, 23.0, p.text)
                .grow(1.0)
                .min_w(0.0)
                .max_lines(2),
        )
        .child(badge(badge_label, badge_color, dark).key("panel-badge"))
}

fn logo(dark: bool) -> El {
    let p = palette(dark);
    el().size(40.0, 40.0)
        .corners([12.0, 3.0, 12.0, 3.0])
        .fill(p.accent)
        .center()
        .child(mono_text("VZ", 14.0, 800.0, p.accent_text))
}

fn nav_tab(
    state: &AppState,
    dark: bool,
    key: &'static str,
    label: &'static str,
    target: Screen,
) -> El {
    let p = palette(dark);
    let active = state.screen == target;
    col()
        .key(key)
        .role("button")
        .label(label)
        .checked(active)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .items_center()
        .gap(6.0)
        .px(8.0)
        .pt(8.0)
        .fill(Color::TRANSPARENT)
        .hover(p.text.alpha(0.035))
        .press(p.text.alpha(0.07))
        .focus_ring(1.5, 3.0, p.accent.alpha(0.55))
        .motion(tok::motion::SNAPPY)
        .press_offset(0.0, 1.0)
        .child(small_text(
            label,
            12.0,
            if active { 650.0 } else { 500.0 },
            if active { p.text } else { p.text_muted },
        ))
        .child(
            el().w(34.0)
                .h(2.0)
                .fill(if active { p.accent } else { Color::TRANSPARENT }),
        )
        .on_press(move |state: &mut AppState, _tx: &mut Tx| {
            if target == Screen::Settings {
                state.vz_block_size_note = None;
            }
            state.screen = target;
        })
}

fn top_bar(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let mut bar = row()
        .key("top-bar")
        .w_full()
        .h(62.0)
        .items_center()
        .gap(12.0)
        .px(2.0)
        .child(logo(dark))
        .child(
            col()
                .gap(1.0)
                .child(
                    row()
                        .gap(0.0)
                        .child(
                            text("VOID")
                                .font(TextStyle::new(16.0, 780.0).tracking(1.55))
                                .color(p.text),
                        )
                        .child(
                            text("ZIP")
                                .font(TextStyle::new(16.0, 780.0).tracking(1.55))
                                .color(p.accent),
                        ),
                )
                .child(small_text(tr!("本地压缩工具"), 9.8, 500.0, p.text_muted)),
        )
        .child(el().w(1.0).h(25.0).fill(p.line_strong))
        .child(nav_tab(
            state,
            dark,
            "nav-archive",
            tr!("浏览"),
            Screen::Browse,
        ))
        .child(nav_tab(
            state,
            dark,
            "nav-build",
            tr!("打包"),
            Screen::Create,
        ))
        .child(nav_tab(
            state,
            dark,
            "nav-settings",
            tr!("设置"),
            Screen::Settings,
        ))
        .child(el().grow(1.0))
        .child(quiet_button(
            "open-archive-top",
            tr!("打开压缩包"),
            dark,
            state.busy,
            |state: &mut AppState, tx: &mut Tx| pick_archive(state, tx),
        ));
    if state.screen != Screen::Create {
        bar = bar.child(secondary_button(
            "new-archive-top",
            tr!("新建压缩包"),
            dark,
            state.busy,
            |state: &mut AppState, _tx: &mut Tx| {
                state.screen = Screen::Create;
            },
        ));
    }
    bar
}

fn skeleton(width: f32, height: f32, radius: f32, dark: bool) -> El {
    let p = palette(dark);
    el().w(width)
        .h(height)
        .radius(radius)
        .fill(p.line_strong)
        .opacity(0.72)
}

fn loading_browse(dark: bool) -> El {
    let p = palette(dark);
    let left = col()
        .grow(1.0)
        .min_w(0.0)
        .justify_center()
        .gap(16.0)
        .pr(18.0)
        .child(skeleton(124.0, 11.0, 3.0, dark))
        .child(skeleton(356.0, 54.0, 8.0, dark))
        .child(skeleton(430.0, 15.0, 4.0, dark))
        .child(skeleton(320.0, 15.0, 4.0, dark))
        .child(
            row()
                .gap(9.0)
                .child(skeleton(116.0, 36.0, 8.0, dark))
                .child(skeleton(112.0, 36.0, 8.0, dark)),
        )
        .child(
            row()
                .w_full()
                .gap(24.0)
                .pt(8.0)
                .child(skeleton(96.0, 42.0, 5.0, dark))
                .child(skeleton(96.0, 42.0, 5.0, dark))
                .child(skeleton(96.0, 42.0, 5.0, dark)),
        );

    let right = col()
        .w(DROP_ZONE_WIDTH)
        .h_full()
        .min_h(0.0)
        .padding(22.0)
        .gap(14.0)
        .fill(p.panel)
        .corners(PANEL_CORNERS)
        .border(1.0, p.line_strong)
        .child(
            row()
                .w_full()
                .justify_end()
                .child(skeleton(116.0, 20.0, 3.0, dark)),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .gap(14.0)
                .child(skeleton(108.0, 108.0, 54.0, dark))
                .child(skeleton(178.0, 27.0, 5.0, dark))
                .child(skeleton(210.0, 14.0, 4.0, dark))
                .child(skeleton(210.0, 14.0, 4.0, dark))
                .child(skeleton(124.0, 36.0, 8.0, dark)),
        )
        .child(small_text(
            tr!("正在读取压缩包…"),
            10.8,
            450.0,
            p.text_muted,
        ));

    row()
        .key("loading-state")
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(28.0)
        .child(left)
        .child(right)
}

fn error_banner(message: &Message, dark: bool) -> El {
    let p = palette(dark);
    row()
        .key("error-banner")
        .role("alert")
        .label(message.text.clone())
        .w_full()
        .min_h(42.0)
        .items_center()
        .gap(10.0)
        .px(12.0)
        .py(8.0)
        .radius(8.0)
        .fill(p.danger.alpha(0.08))
        .border(1.0, p.danger.alpha(0.3))
        .child(icon(&ALERT_ICON, 16.0).color(p.danger))
        .child(
            text(message.text.clone())
                .font(TextStyle::new(11.0, 480.0).lh(16.0))
                .color(p.text)
                .grow(1.0)
                .max_lines(2),
        )
        .child(
            el().key("dismiss-error")
                .role("button")
                .label(tr!("关闭错误提示"))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .size(26.0, 26.0)
                .radius(5.0)
                .center()
                .hover(p.text.alpha(0.06))
                .press(p.text.alpha(0.1))
                .focus_ring(1.5, 2.0, p.accent.alpha(0.55))
                .child(icon(&CLOSE_ICON, 14.0).color(p.text_muted))
                .on_press(|state: &mut AppState, _tx: &mut Tx| state.message = None),
        )
}

fn meta_block(title: &'static str, detail: &'static str, dark: bool) -> El {
    let p = palette(dark);
    col()
        .gap(3.0)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(el().size(4.0, 4.0).radius(2.0).fill(p.accent))
                .child(small_text(title, 11.5, 620.0, p.text)),
        )
        .child(small_text(detail, 10.0, 420.0, p.text_muted))
}

fn empty_browse(dark: bool, drop_active: bool) -> El {
    let p = palette(dark);
    let left = col()
        .key("empty-hero")
        .grow(1.0)
        .min_w(0.0)
        .justify_center()
        .gap(18.0)
        .pr(18.0)
        .child(display_text(tr!("文件归档，\n不必绕路。"), 46.0, p.text))
        .child(
            text(tr!(
                "打开 ZIP、7Z、RAR 或 VZ 查看内容，或者选择文件直接打包。所有操作都在本机完成。"
            ))
            .font(TextStyle::new(13.0, 430.0).lh(20.0))
            .color(p.text_soft)
            .max_w(430.0),
        )
        .child(
            row()
                .items_center()
                .gap(9.0)
                .child(primary_button(
                    "pick-archive-hero",
                    tr!("打开压缩包"),
                    dark,
                    false,
                    |state: &mut AppState, tx: &mut Tx| pick_archive(state, tx),
                ))
                .child(secondary_button(
                    "create-hero",
                    tr!("新建压缩包"),
                    dark,
                    false,
                    |state: &mut AppState, _tx: &mut Tx| {
                        state.screen = Screen::Create;
                    },
                )),
        )
        .child(
            row()
                .w_full()
                .gap(24.0)
                .pt(8.0)
                .child(meta_block(tr!("本地处理"), tr!("不上传文件"), dark))
                .child(meta_block(tr!("拖放优先"), tr!("直接拖入窗口"), dark))
                .child(meta_block(tr!("安全解压"), tr!("路径穿越校验"), dark)),
        );

    let drop_zone =
        col()
            .key("drop-zone")
            .role("group")
            .label(tr!("压缩包拖放区域"))
            .w(DROP_ZONE_WIDTH)
            .h_full()
            .min_h(420.0)
            .padding(22.0)
            .gap(14.0)
            .fill(if drop_active {
                p.accent.alpha(0.09)
            } else {
                p.panel
            })
            .corners(PANEL_CORNERS)
            .border(
                if drop_active { 1.5 } else { 1.0 },
                if drop_active { p.accent } else { p.line_strong },
            )
            .child(
                row().w_full().items_center().child(el().grow(1.0)).child(
                    badge("ZIP / 7Z / RAR / VZ", p.accent, dark).key("supported-formats-badge"),
                ),
            )
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .center()
                    .gap(14.0)
                    .child(
                        el().size(108.0, 108.0)
                            .radius(54.0)
                            .border(1.0, p.accent.alpha(0.45))
                            .center()
                            .child(
                                el().size(68.0, 68.0)
                                    .corners([14.0, 4.0, 14.0, 4.0])
                                    .fill(p.accent.alpha(0.11))
                                    .border(1.0, p.accent.alpha(0.28))
                                    .center()
                                    .child(icon(&ARROW_DOWN_ICON, 28.0).color(p.accent)),
                            ),
                    )
                    .child(heading_text(tr!("拖入压缩包"), 25.0, p.text))
                    .child(small_text(
                        tr!("也可以点击下方按钮选择压缩包"),
                        11.5,
                        420.0,
                        p.text_soft,
                    ))
                    .child(small_text(
                        tr!("浏览内容，或解压到独立目录"),
                        11.5,
                        420.0,
                        p.text_soft,
                    ))
                    .child(secondary_button(
                        "pick-archive-drop",
                        tr!("选择压缩包"),
                        dark,
                        false,
                        |state: &mut AppState, tx: &mut Tx| pick_archive(state, tx),
                    )),
            )
            .child(
                row()
                    .w_full()
                    .items_center()
                    .child(micro_text("CTRL / CMD + O", p.text_muted))
                    .child(el().grow(1.0))
                    .child(micro_text(tr!("不上传"), p.text_muted)),
            );

    row()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(28.0)
        .child(left)
        .child(drop_zone)
}

fn column_header(title: &'static str, width: Option<f32>, dark: bool, grow: bool) -> El {
    let p = palette(dark);
    let mut cell = micro_text(title, p.text_muted);
    if grow {
        cell = cell.grow(1.0);
    }
    if let Some(width) = width {
        cell = row().w(width).justify_end().child(cell);
    }
    cell
}

fn entry_row(entry: &voidzip::archive::ArchiveEntry, dark: bool) -> El {
    let p = palette(dark);
    let (tag, tag_color) = if entry.is_dir {
        ("DIR".to_owned(), p.accent)
    } else {
        match entry.path.rsplit('.').next() {
            Some(extension) if extension.len() <= 5 => {
                (extension.to_ascii_uppercase(), p.text_muted)
            }
            _ => ("FILE".to_owned(), p.text_muted),
        }
    };
    let size = if entry.is_dir {
        "—".into()
    } else {
        format_bytes(entry.size)
    };
    let packed = match entry.compressed_size {
        Some(size) if !entry.is_dir => format_bytes(size),
        _ => "—".into(),
    };
    let ratio = match entry.compressed_size {
        Some(compressed) if !entry.is_dir && entry.size > 0 => {
            percent_text(compressed.min(entry.size), entry.size)
        }
        _ => "—".into(),
    };

    row()
        .role("listitem")
        .w_full()
        .h(44.0)
        .items_center()
        .gap(12.0)
        .px(10.0)
        .fill(Color::TRANSPARENT)
        .hover(p.text.alpha(0.022))
        .border_sides([0.0, 0.0, 0.0, 1.0], p.line)
        .child(
            el().w(38.0)
                .h(24.0)
                .radius(4.0)
                .fill(tag_color.alpha(0.08))
                .center()
                .child(micro_text(tag, tag_color)),
        )
        .child(
            text(entry.path.clone())
                .font(TextStyle::new(11.8, 460.0))
                .color(if entry.is_dir { p.accent } else { p.text })
                .grow(1.0)
                .truncate_fade(),
        )
        .child(
            row()
                .w(92.0)
                .justify_end()
                .child(mono_text(size, 10.8, 500.0, p.text_soft)),
        )
        .child(
            row()
                .w(92.0)
                .justify_end()
                .child(mono_text(packed, 10.8, 500.0, p.text_soft)),
        )
        .child(
            row()
                .w(55.0)
                .justify_end()
                .child(mono_text(ratio, 10.5, 560.0, p.text_muted)),
        )
        .child(if entry.encrypted {
            row()
                .w(28.0)
                .justify_center()
                .child(micro_text("ENC", p.accent))
        } else {
            el().w(28.0)
        })
}

fn info_line(label: &'static str, value: String, dark: bool, emphasis: bool) -> El {
    let p = palette(dark);
    row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(micro_text(label, p.text_muted).max_w(96.0).max_lines(3))
        .child(el().grow(1.0))
        .child(
            mono_text(
                value,
                11.5,
                if emphasis { 680.0 } else { 520.0 },
                if emphasis { p.accent } else { p.text },
            )
            .max_w(142.0)
            .max_lines(3),
        )
}

fn summary_panel(state: &AppState, summary: &ArchiveSummary, dark: bool) -> El {
    let p = palette(dark);
    let ratio = summary.compression_ratio();
    let ratio_text = ratio
        .map(|value| format!("{:.1}%", value * 100.0))
        .unwrap_or_else(|| "—".into());
    let bar_width = ratio.map(|value| (246.0 * value.clamp(0.0, 1.0)).max(3.0) as f32);

    let mut details =
        col()
            .key("summary-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(9.0)
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(14.0)
            .child(info_line(
                tr!("文件"),
                summary.file_count.to_string(),
                dark,
                false,
            ))
            .child(info_line(
                tr!("原始大小"),
                format_bytes(summary.total_size),
                dark,
                false,
            ))
            .child(info_line(
                tr!("磁盘大小"),
                format_bytes(summary.archive_size),
                dark,
                false,
            ))
            .child(info_line(
                tr!("压缩数据"),
                summary
                    .compressed_size
                    .map(format_bytes)
                    .unwrap_or_else(|| tr!("未公开").into()),
                dark,
                false,
            ))
            .child(
                col()
                    .w_full()
                    .gap(7.0)
                    .child(
                        row()
                            .w_full()
                            .items_center()
                            .child(micro_text(tr!("压缩率"), p.text_muted))
                            .child(el().grow(1.0))
                            .child(mono_text(ratio_text, 11.0, 650.0, p.accent)),
                    )
                    .child(row().w_full().h(4.0).radius(2.0).fill(p.line_strong).child(
                        el().w(bar_width.unwrap_or(3.0)).h(4.0).radius(2.0).fill(
                            if ratio.is_some() {
                                p.accent
                            } else {
                                p.text_muted.alpha(0.35)
                            },
                        ),
                    )),
            );

    if summary.format == ArchiveFormat::Rar {
        details = details.child(micro_text(tr!("RAR 只读"), p.text_muted));
    } else if summary.format == ArchiveFormat::Vz {
        details = details.child(micro_text(tr!("VZ 原生容器 · 3-bit 块算法表"), p.accent));
    }

    col()
        .key("summary-panel")
        .w(SIDE_PANEL_WIDTH)
        .h_full()
        .min_h(0.0)
        .padding(18.0)
        .gap(11.0)
        .fill(p.panel)
        .corners(PANEL_CORNERS)
        .border(1.0, p.line)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(10.0)
                .child(mono_text(summary.format.label(), 42.0, 800.0, p.accent).grow(1.0))
                .child(badge(
                    trf!("{count} 项", count = summary.entry_count),
                    p.text_soft,
                    dark,
                )),
        )
        .child(
            text(summary.file_name.clone())
                .font(TextStyle::new(11.5, 520.0))
                .color(p.text_soft)
                .max_lines(2)
                .elide_middle(),
        )
        .child(divider(dark))
        .child(details)
        .child(divider(dark))
        .child(
            primary_button(
                "extract-quick",
                tr!("快速解压"),
                dark,
                state.busy,
                |state: &mut AppState, _tx: &mut Tx| state.extract_beside_archive(),
            )
            .w_full(),
        )
        .child(
            secondary_button(
                "extract-choose",
                tr!("选择解压位置"),
                dark,
                state.busy,
                |state: &mut AppState, tx: &mut Tx| pick_extract_folder(state, tx),
            )
            .w_full(),
        )
        .child(
            micro_text(tr!("同名目录自动编号，不覆盖已有内容"), p.text_muted)
                .w_full()
                .max_lines(3),
        )
}
fn archive_view(state: &AppState, summary: &ArchiveSummary, dark: bool) -> El {
    let p = palette(dark);
    let path = state
        .archive_path
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default();

    let mut list = col()
        .key("entry-list")
        .role("list")
        .label(tr!("压缩包条目"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(18.0);
    if summary.entries.is_empty() {
        list = list.child(col().w_full().h(190.0).center().child(small_text(
            tr!("这个压缩包没有条目"),
            12.0,
            450.0,
            p.text_muted,
        )));
    } else {
        for entry in &summary.entries {
            list = list.child(entry_row(entry, dark));
        }
    }

    let main = col()
        .key("archive-main")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .gap(12.0)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    display_text(summary.file_name.clone(), 31.0, p.text)
                        .max_lines(1)
                        .elide_middle(),
                )
                .child(
                    text(path)
                        .font(TextStyle::new(10.5, 420.0))
                        .color(p.text_muted)
                        .w_full()
                        .max_lines(1)
                        .elide_middle(),
                ),
        )
        .child(el().h(8.0))
        .child(
            row()
                .w_full()
                .h(24.0)
                .items_center()
                .gap(12.0)
                .px(10.0)
                .child(el().w(38.0))
                .child(column_header(tr!("路径"), None, dark, true))
                .child(column_header(tr!("原始"), Some(92.0), dark, false))
                .child(column_header(tr!("压缩后"), Some(92.0), dark, false))
                .child(column_header(tr!("占比"), Some(55.0), dark, false))
                .child(el().w(28.0)),
        )
        .child(divider(dark))
        .child(list);

    row()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(22.0)
        .child(main)
        .child(summary_panel(state, summary, dark))
}

fn input_row(index: usize, path: &Path, dark: bool) -> El {
    let p = palette(dark);
    let name = display_name(path);
    let kind = if path.is_dir() {
        tr!("文件夹")
    } else {
        tr!("文件")
    };
    row()
        .role("listitem")
        .w_full()
        .h(48.0)
        .items_center()
        .gap(11.0)
        .px(9.0)
        .fill(Color::TRANSPARENT)
        .hover(p.text.alpha(0.022))
        .border_sides([0.0, 0.0, 0.0, 1.0], p.line)
        .child(
            el().w(38.0)
                .h(26.0)
                .radius(4.0)
                .fill(p.text_muted.alpha(0.08))
                .center()
                .child(small_text(kind, 9.2, 650.0, p.text_muted)),
        )
        .child(
            small_text(name, 12.0, 520.0, p.text)
                .grow(1.0)
                .truncate_fade(),
        )
        .child(
            el().key(format!("remove-input-{index}"))
                .role("button")
                .label(trf!("移除 {path}", path = path.display()))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .size(26.0, 26.0)
                .radius(4.0)
                .center()
                .hover(p.text.alpha(0.06))
                .press(p.text.alpha(0.1))
                .focus_ring(1.5, 2.0, p.accent.alpha(0.55))
                .child(icon(&CLOSE_ICON, 14.0).color(p.text_muted))
                .on_press(move |state: &mut AppState, _tx: &mut Tx| {
                    if index < state.create_inputs.len() {
                        state.create_inputs.remove(index);
                        state.vz_block_size_note = None;
                    }
                }),
        )
}

fn format_selector(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let detail = match state.create_format {
        ArchiveFormat::Zip => tr!("Deflate · 兼容性优先"),
        ArchiveFormat::SevenZ => tr!("LZMA2 · 更高压缩率"),
        ArchiveFormat::Vz => tr!("VZ v2 · 块级多算法与 3-bit 算法记录"),
        ArchiveFormat::Rar => tr!("RAR 仅支持读取"),
    };
    col()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(
            row()
                .key("format-selector")
                .role("radiogroup")
                .label(tr!("压缩格式"))
                .w_full()
                .items_center()
                .gap(6.0)
                .child(format_tab(
                    "format-zip",
                    "ZIP",
                    state.create_format == ArchiveFormat::Zip,
                    dark,
                    |state: &mut AppState, _tx: &mut Tx| {
                        state.create_format = ArchiveFormat::Zip;
                    },
                ))
                .child(format_tab(
                    "format-7z",
                    "7Z",
                    state.create_format == ArchiveFormat::SevenZ,
                    dark,
                    |state: &mut AppState, _tx: &mut Tx| {
                        state.create_format = ArchiveFormat::SevenZ;
                    },
                ))
                .child(format_tab(
                    "format-vz",
                    "VZ",
                    state.create_format == ArchiveFormat::Vz,
                    dark,
                    |state: &mut AppState, _tx: &mut Tx| {
                        state.create_format = ArchiveFormat::Vz;
                    },
                )),
        )
        .child(
            small_text(detail, 10.0, 420.0, p.text_muted)
                .key("format-detail")
                .w_full()
                .max_lines(2),
        )
}

fn format_tab<F>(
    key: &'static str,
    label: &'static str,
    selected: bool,
    dark: bool,
    on_press: F,
) -> El
where
    F: Fn(&mut AppState, &mut Tx) + 'static,
{
    let p = palette(dark);
    el().key(key)
        .role("radio")
        .label(label)
        .checked(selected)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .grow(1.0)
        .h(36.0)
        .radius(7.0)
        .items_center()
        .justify_center()
        .fill(if selected {
            p.accent.alpha(0.12)
        } else {
            p.text.alpha(0.025)
        })
        .hover(p.text.alpha(0.05))
        .press(p.text.alpha(0.085))
        .border(
            1.0,
            if selected {
                p.accent.alpha(0.55)
            } else {
                p.line
            },
        )
        .hover_border(if selected { p.accent } else { p.line_strong })
        .focus_ring(1.5, 3.0, p.accent.alpha(0.55))
        .motion(tok::motion::SNAPPY)
        .child(mono_text(
            label,
            14.0,
            760.0,
            if selected { p.accent } else { p.text_soft },
        ))
        .on_press(on_press)
}
fn auto_compress_toggle(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let selected = state.auto_compress;
    let detail = match state.create_format {
        ArchiveFormat::SevenZ => tr!("试压 5 种算法；较慢，选择最小结果"),
        _ => tr!("试压 6 种算法；较慢，兼容性可能变化"),
    };
    let switch = if selected {
        row()
            .key("auto-compress-switch")
            .w(32.0)
            .h(18.0)
            .radius(9.0)
            .padding(2.0)
            .justify_end()
            .fill(p.accent)
            .child(el().size(14.0, 14.0).radius(7.0).fill(p.accent_text))
    } else {
        row()
            .key("auto-compress-switch")
            .w(32.0)
            .h(18.0)
            .radius(9.0)
            .padding(2.0)
            .justify_start()
            .fill(p.line_strong)
            .child(el().size(14.0, 14.0).radius(7.0).fill(p.text_muted))
    };

    row()
        .key("auto-compress")
        .role("switch")
        .label(tr!("自动选择最高压缩率"))
        .checked(selected)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .padding(10.0)
        .gap(12.0)
        .items_center()
        .radius(8.0)
        .fill(if selected {
            p.accent.alpha(0.09)
        } else {
            p.text.alpha(0.025)
        })
        .hover(p.text.alpha(0.045))
        .press(p.text.alpha(0.075))
        .border(
            1.0,
            if selected {
                p.accent.alpha(0.4)
            } else {
                p.line
            },
        )
        .hover_border(if selected {
            p.accent.alpha(0.65)
        } else {
            p.line_strong
        })
        .focus_ring(1.5, 3.0, p.accent.alpha(0.55))
        .motion(tok::motion::SNAPPY)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    small_text(
                        tr!("自动选择最高压缩率"),
                        11.2,
                        600.0,
                        if selected { p.accent } else { p.text },
                    )
                    .max_lines(2),
                )
                .child(small_text(detail, 9.6, 420.0, p.text_muted).max_lines(3)),
        )
        .child(switch.shrink())
        .on_press(|state: &mut AppState, _tx: &mut Tx| {
            state.auto_compress = !state.auto_compress;
        })
}

fn create_view(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let can_create = !state.create_inputs.is_empty() && !state.busy;
    let zip_selected = state.create_format == ArchiveFormat::Zip;
    let vz_selected = state.create_format == ArchiveFormat::Vz;
    let vz_auto_blocks = state.vz_options.block_enabled && state.vz_options.auto_block_codec;

    let mut input_list = col()
        .role("list")
        .label(tr!("待压缩项目"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(16.0);
    if state.create_inputs.is_empty() {
        input_list = input_list.child(
            col()
                .w_full()
                .h(210.0)
                .center()
                .gap(8.0)
                .child(
                    el().size(42.0, 42.0)
                        .radius(21.0)
                        .border(1.0, p.line_strong)
                        .center()
                        .child(icon(&PLUS_ICON, 20.0).color(p.text_muted)),
                )
                .child(heading_text(tr!("还没有待压缩项目"), 16.0, p.text))
                .child(small_text(
                    tr!("添加文件或文件夹后即可创建压缩包"),
                    10.8,
                    420.0,
                    p.text_muted,
                )),
        );
    } else {
        for (index, path) in state.create_inputs.iter().enumerate() {
            input_list = input_list.child(input_row(index, path, dark));
        }
    }

    let mut create_actions = row()
        .key("build-actions")
        .items_center()
        .gap(10.0)
        .child(secondary_button(
            "add-files",
            tr!("添加文件"),
            dark,
            state.busy,
            |state: &mut AppState, tx: &mut Tx| pick_create_files(state, tx),
        ))
        .child(secondary_button(
            "add-folder",
            tr!("添加文件夹"),
            dark,
            state.busy,
            |state: &mut AppState, tx: &mut Tx| pick_create_folder(state, tx),
        ));
    if !state.create_inputs.is_empty() {
        create_actions = create_actions.child(quiet_button(
            "clear-inputs",
            tr!("清空"),
            dark,
            state.busy,
            |state: &mut AppState, _tx: &mut Tx| {
                state.create_inputs.clear();
                state.vz_block_size_note = None;
                state.message = Some(Message::info(tr!("已清空待压缩项目")));
            },
        ));
    }

    let left = col()
        .key("build-main")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .gap(13.0)
        .child(
            row()
                .key("build-header")
                .w_full()
                .items_center()
                .flex_wrap()
                .gap(10.0)
                .child(
                    col()
                        .key("build-title")
                        .grow(1.0)
                        .min_w(320.0)
                        .gap(4.0)
                        .child(display_text(tr!("选择要打包的内容"), 31.0, p.text).max_lines(2)),
                )
                .child(create_actions),
        )
        .child(
            col()
                .key("create-list-panel")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(8.0)
                .fill(p.panel)
                .corners([14.0, 4.0, 14.0, 4.0])
                .border(1.0, p.line)
                .child(input_list),
        );

    let strategy = if vz_selected {
        if vz_auto_blocks {
            trf!(
                "{preset} 自动选码",
                preset = state.vz_options.search_preset.label()
            )
        } else {
            state.vz_options.archive_codec.label().into()
        }
    } else if state.auto_compress {
        tr!("自动试压").into()
    } else if zip_selected {
        "DEFLATE".into()
    } else {
        "LZMA2".into()
    };
    let strategy_emphasis = if vz_selected {
        vz_auto_blocks
    } else {
        state.auto_compress
    };

    let settings_scroll = col()
        .key("build-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(9.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(18.0)
        .child(format_selector(state, dark))
        .child(if vz_selected {
            create_vz_controls(state, dark)
        } else {
            auto_compress_toggle(state, dark)
        })
        .child(divider(dark))
        .child(info_line(tr!("压缩"), strategy, dark, strategy_emphasis))
        .child(info_line(
            tr!("扩展名"),
            format!(".{}", state.create_format.extension()),
            dark,
            true,
        ));

    let right = col()
        .key("build-settings")
        .w(SIDE_PANEL_WIDTH)
        .h_full()
        .min_h(0.0)
        .padding(18.0)
        .gap(11.0)
        .fill(p.panel_alt)
        .corners(PANEL_CORNERS)
        .border(1.0, p.line)
        .child(panel_heading(
            tr!("打包设置"),
            trf!("{count} 项", count = state.create_inputs.len()),
            p.text_soft,
            dark,
        ))
        .child(
            small_text(
                tr!("选择格式和压缩策略，然后保存到本地。"),
                10.6,
                420.0,
                p.text_soft,
            )
            .w_full()
            .max_lines(2),
        )
        .child(settings_scroll)
        .child(divider(dark))
        .child(
            primary_button(
                "create-confirm",
                tr!("创建压缩包"),
                dark,
                !can_create,
                |state: &mut AppState, tx: &mut Tx| save_new_archive(state, tx),
            )
            .w_full(),
        )
        .child(micro_text(tr!("后台执行，不阻塞界面"), p.text_muted).key("create-footer-note"));
    row()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(22.0)
        .child(left)
        .child(right)
}
fn switch_visual(key: impl Into<String>, selected: bool, dark: bool) -> El {
    let key = key.into();
    let p = palette(dark);
    if selected {
        row()
            .key(key.clone())
            .w(32.0)
            .h(18.0)
            .radius(9.0)
            .padding(2.0)
            .justify_end()
            .fill(p.accent)
            .child(el().size(14.0, 14.0).radius(7.0).fill(p.accent_text))
    } else {
        row()
            .key(key)
            .w(32.0)
            .h(18.0)
            .radius(9.0)
            .padding(2.0)
            .justify_start()
            .fill(p.line_strong)
            .child(el().size(14.0, 14.0).radius(7.0).fill(p.text_muted))
    }
}

#[derive(Clone, Copy)]
struct SettingSpec {
    key: &'static str,
    role: &'static str,
    title: &'static str,
    detail: &'static str,
    selected: bool,
    enabled: bool,
}

fn setting_row<F>(spec: SettingSpec, dark: bool, on_press: F) -> El
where
    F: Fn(&mut AppState, &mut Tx) + 'static,
{
    let SettingSpec {
        key,
        role,
        title,
        detail,
        selected,
        enabled,
    } = spec;
    let p = palette(dark);
    row()
        .key(key)
        .role(role)
        .label(title)
        .checked(selected)
        .focusable(true)
        .cursor(if enabled {
            Cursor::Pointer
        } else {
            Cursor::Default
        })
        .w_full()
        .min_h(54.0)
        .padding(12.0)
        .gap(12.0)
        .items_center()
        .radius(8.0)
        .fill(if selected {
            p.accent.alpha(0.075)
        } else {
            p.text.alpha(0.02)
        })
        .hover(p.text.alpha(0.04))
        .press(p.text.alpha(0.07))
        .border(
            1.0,
            if selected {
                p.accent.alpha(0.32)
            } else {
                p.line
            },
        )
        .hover_border(if selected {
            p.accent.alpha(0.55)
        } else {
            p.line_strong
        })
        .focus_ring(1.5, 3.0, p.accent.alpha(0.55))
        .motion(tok::motion::SNAPPY)
        .disabled(!enabled)
        .opacity(if enabled { 1.0 } else { 0.5 })
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(small_text(title, 11.6, 620.0, p.text).max_lines(2))
                .child(small_text(detail, 9.8, 420.0, p.text_muted).max_lines(4)),
        )
        .child(switch_visual(format!("{key}-switch"), selected, dark))
        .on_press(on_press)
}

fn step_preset<T: Ord + Copy>(presets: &[T], current: T, direction: isize) -> T {
    if presets.is_empty() {
        return current;
    }
    if direction >= 0 {
        presets
            .iter()
            .copied()
            .find(|candidate| *candidate > current)
            .unwrap_or(*presets.last().expect("presets are not empty"))
    } else {
        presets
            .iter()
            .rev()
            .copied()
            .find(|candidate| *candidate < current)
            .unwrap_or(*presets.first().expect("presets are not empty"))
    }
}

fn step_button<F>(
    key: String,
    symbol: &'static str,
    label: String,
    dark: bool,
    disabled: bool,
    on_press: F,
) -> El
where
    F: Fn(&mut AppState, &mut Tx) + 'static,
{
    let p = palette(dark);
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .size(28.0, 28.0)
        .radius(5.0)
        .border(1.0, p.line_strong)
        .center()
        .fill(Color::TRANSPARENT)
        .hover(p.text.alpha(0.06))
        .press(p.text.alpha(0.1))
        .focus_ring(1.5, 2.0, p.accent.alpha(0.55))
        .motion(tok::motion::SNAPPY)
        .disabled(disabled)
        .opacity(if disabled { 0.38 } else { 1.0 })
        .child(mono_text(
            symbol,
            12.5,
            650.0,
            if disabled { p.text_muted } else { p.text },
        ))
        .on_press(on_press)
}

struct StepperVisual {
    value: String,
    dark: bool,
    enabled: bool,
}

fn step_visual(value: impl Into<String>, dark: bool, enabled: bool) -> StepperVisual {
    StepperVisual {
        value: value.into(),
        dark,
        enabled,
    }
}

fn stepper_control_row<D, I>(
    key: &'static str,
    title: &'static str,
    detail: &'static str,
    visual: StepperVisual,
    on_dec: D,
    on_inc: I,
) -> El
where
    D: Fn(&mut AppState, &mut Tx) + 'static,
    I: Fn(&mut AppState, &mut Tx) + 'static,
{
    let StepperVisual {
        value,
        dark,
        enabled,
    } = visual;
    let p = palette(dark);
    col()
        .key(key)
        .role("group")
        .label(title)
        .w_full()
        .min_h(58.0)
        .padding(11.0)
        .gap(5.0)
        .radius(8.0)
        .fill(p.text.alpha(0.02))
        .border(1.0, p.line)
        .opacity(if enabled { 1.0 } else { 0.5 })
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    small_text(title, 11.4, 620.0, p.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(2),
                )
                .child(mono_text(value, 10.8, 650.0, p.text).shrink().max_lines(1)),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    small_text(detail, 9.6, 420.0, p.text_muted)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(4),
                )
                .child(
                    row()
                        .items_center()
                        .gap(4.0)
                        .shrink()
                        .child(step_button(
                            format!("{key}-dec"),
                            "−",
                            trf!("减少 {title}", title = title),
                            dark,
                            !enabled,
                            on_dec,
                        ))
                        .child(step_button(
                            format!("{key}-inc"),
                            "+",
                            trf!("增加 {title}", title = title),
                            dark,
                            !enabled,
                            on_inc,
                        )),
                ),
        )
}

fn settings_tab_button(
    key: &'static str,
    label: &'static str,
    active: bool,
    dark: bool,
    target: SettingsTab,
) -> El {
    let p = palette(dark);
    el().key(key)
        .role("tab")
        .label(label)
        .checked(active)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(32.0)
        .min_w(84.0)
        .px(12.0)
        .radius(6.0)
        .items_center()
        .justify_center()
        .fill(if active {
            p.accent.alpha(0.12)
        } else {
            Color::TRANSPARENT
        })
        .hover(p.text.alpha(0.045))
        .press(p.text.alpha(0.08))
        .border(1.0, if active { p.accent.alpha(0.5) } else { p.line })
        .focus_ring(1.5, 3.0, p.accent.alpha(0.55))
        .motion(tok::motion::SNAPPY)
        .child(
            small_text(
                label,
                11.0,
                if active { 650.0 } else { 520.0 },
                if active { p.accent } else { p.text_soft },
            )
            .max_lines(1),
        )
        .on_press(move |state: &mut AppState, _tx: &mut Tx| state.settings_tab = target)
}

fn auto_block_size_row(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let options = state.vz_options.normalized();
    let row_enabled = options.block_enabled && !state.busy;
    let auto_disabled = state.create_inputs.is_empty() || state.busy || !options.block_enabled;

    let auto_button = el()
        .key("vz-auto-size")
        .role("button")
        .label(tr!("自动选块大小"))
        .focusable(true)
        .cursor(if auto_disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .size(48.0, 28.0)
        .radius(5.0)
        .border(1.0, p.accent.alpha(0.48))
        .fill(p.accent.alpha(if auto_disabled { 0.04 } else { 0.09 }))
        .hover(p.accent.alpha(0.17))
        .press(p.accent.alpha(0.24))
        .focus_ring(1.5, 2.0, p.accent.alpha(0.55))
        .motion(tok::motion::SNAPPY)
        .disabled(auto_disabled)
        .opacity(if auto_disabled { 0.4 } else { 1.0 })
        .center()
        .child(small_text(
            tr!("自动"),
            10.0,
            650.0,
            if auto_disabled {
                p.text_muted
            } else {
                p.accent
            },
        ))
        .on_press(|state: &mut AppState, _tx: &mut Tx| {
            if state.create_inputs.is_empty() || state.busy {
                return;
            }
            let inputs = state.create_inputs.clone();
            let options = state.vz_options.normalized();
            state.start_task(Task::RecommendVzBlockSize { inputs, options });
        });

    col()
        .key("create-vz-block-size")
        .role("group")
        .label(tr!("块大小"))
        .w_full()
        .min_h(58.0)
        .padding(11.0)
        .gap(5.0)
        .radius(8.0)
        .fill(p.text.alpha(0.02))
        .border(1.0, p.line)
        .opacity(if row_enabled { 1.0 } else { 0.5 })
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    small_text(tr!("块大小"), 11.4, 620.0, p.text)
                        .grow(1.0)
                        .min_w(0.0)
                        .max_lines(1)
                        .elide_middle(),
                )
                .child(
                    mono_text(
                        format!("{} MiB", options.block_size_mib),
                        10.8,
                        650.0,
                        p.text,
                    )
                    .shrink()
                    .max_lines(1),
                )
                .child(auto_button),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    small_text(
                        tr!("MiB；自动按钮比较压缩收益与 3-bit 算法表开销"),
                        9.6,
                        420.0,
                        p.text_muted,
                    )
                    .grow(1.0)
                    .min_w(0.0)
                    .max_lines(3),
                )
                .child(
                    row()
                        .items_center()
                        .gap(4.0)
                        .shrink()
                        .child(step_button(
                            "create-vz-block-size-dec".into(),
                            "−",
                            tr!("减少 块大小").into(),
                            dark,
                            !row_enabled,
                            |state: &mut AppState, _tx: &mut Tx| {
                                state.vz_options.block_size_mib = step_preset(
                                    BLOCK_SIZE_PRESETS,
                                    state.vz_options.block_size_mib,
                                    -1,
                                );
                                state.vz_options = state.vz_options.normalized();
                                state.vz_block_size_note = None;
                            },
                        ))
                        .child(step_button(
                            "create-vz-block-size-inc".into(),
                            "+",
                            tr!("增加 块大小").into(),
                            dark,
                            !row_enabled,
                            |state: &mut AppState, _tx: &mut Tx| {
                                state.vz_options.block_size_mib = step_preset(
                                    BLOCK_SIZE_PRESETS,
                                    state.vz_options.block_size_mib,
                                    1,
                                );
                                state.vz_options = state.vz_options.normalized();
                                state.vz_block_size_note = None;
                            },
                        )),
                ),
        )
}
fn create_vz_controls(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let options = state.vz_options.normalized();
    let busy = state.busy;
    let block_enabled = options.block_enabled;

    let mut panel = col()
        .w_full()
        .min_w(0.0)
        .gap(9.0)
        .child(setting_row(
            SettingSpec {
                key: "create-vz-block",
                role: "switch",
                title: tr!("启用块"),
                detail: tr!("按块独立压缩并记录 3-bit 算法；关闭后按固实组整体打包"),
                selected: block_enabled,
                enabled: !busy,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.block_enabled = !state.vz_options.block_enabled;
                state.vz_block_size_note = None;
            },
        ))
        .child(auto_block_size_row(state, dark))
        .child(setting_row(
            SettingSpec {
                key: "create-vz-auto-codec",
                role: "switch",
                title: tr!("每块自动选最高压缩率"),
                detail: tr!("按预设并发试压；关闭后使用打包算法"),
                selected: options.auto_block_codec,
                enabled: block_enabled && !busy,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.auto_block_codec = !state.vz_options.auto_block_codec;
                state.vz_block_size_note = None;
            },
        ))
        .child(stepper_control_row(
            "create-vz-search-preset",
            tr!("自动选码预设"),
            tr!("TOP2 快 / TOP4 默认 / 全量 8 算法"),
            step_visual(
                options.search_preset.label(),
                dark,
                block_enabled && options.auto_block_codec && !busy,
            ),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.search_preset = state.vz_options.search_preset.previous();
                state.vz_block_size_note = None;
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.search_preset = state.vz_options.search_preset.next();
                state.vz_block_size_note = None;
            },
        ));

    if let Some(note) = &state.vz_block_size_note {
        panel = panel.child(
            small_text(note.clone(), 9.4, 460.0, p.accent)
                .key("vz-block-size-note")
                .w_full()
                .max_lines(2),
        );
    }

    panel
        .child(micro_text(tr!("当前 VZ 参数"), p.text_muted))
        .child(info_line(
            tr!("打包算法"),
            options.archive_codec.label().into(),
            dark,
            !options.block_enabled || !options.auto_block_codec,
        ))
        .child(info_line(
            tr!("压缩等级"),
            options.compression_level.to_string(),
            dark,
            false,
        ))
        .child(info_line(
            tr!("字典 / 内存"),
            format!(
                "{} / {} MiB",
                options.dictionary_size_mib, options.memory_mib
            ),
            dark,
            false,
        ))
        .child(info_line(
            tr!("固实数据"),
            format!("{} MiB", options.solid_data_size_mib),
            dark,
            false,
        ))
        .child(info_line(
            tr!("线程"),
            format!("{}", options.threads),
            dark,
            false,
        ))
        .child(info_line(
            tr!("算法记录"),
            tr!("3 bit / 块").into(),
            dark,
            true,
        ))
        .child(
            quiet_button(
                "open-vz-settings",
                tr!("打开完整 VZ 设置"),
                dark,
                false,
                |state: &mut AppState, _tx: &mut Tx| {
                    state.screen = Screen::Settings;
                    state.settings_tab = SettingsTab::Vz;
                    state.vz_block_size_note = None;
                },
            )
            .w_full(),
        )
}
fn vz_settings_content(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let options = state.vz_options.normalized();
    let block_enabled = options.block_enabled;

    let mut content = col()
        .w_full()
        .min_w(0.0)
        .gap(9.0)
        .child(
            small_text(tr!("容器与块"), 10.2, 620.0, p.text_muted)
                .key("vz-group-core"),
        )
        .child(setting_row(
            SettingSpec {
                key: "vz-block-enabled",
                role: "switch",
                title: tr!("启用块"),
                detail: tr!("按块独立压缩并记录 3-bit 算法；关闭后每个固实组整体打包"),
                selected: block_enabled,
                enabled: true,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.block_enabled = !state.vz_options.block_enabled;
                state.vz_block_size_note = None;
            },
        ))
        .child(stepper_control_row(
            "vz-block-size",
            tr!("块大小"),
            tr!("MiB；每个压缩块的目标上限"),
            step_visual(format!("{} MiB", options.block_size_mib), dark, block_enabled),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.block_size_mib = step_preset(
                    BLOCK_SIZE_PRESETS,
                    state.vz_options.block_size_mib,
                    -1,
                );
                state.vz_options = state.vz_options.normalized();
                state.vz_block_size_note = None;
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.block_size_mib = step_preset(
                    BLOCK_SIZE_PRESETS,
                    state.vz_options.block_size_mib,
                    1,
                );
                state.vz_options = state.vz_options.normalized();
                state.vz_block_size_note = None;
            },
        ))
        .child(setting_row(
            SettingSpec {
                key: "vz-auto-block-codec",
                role: "switch",
                title: tr!("每块自动选最高压缩率"),
                detail: tr!("按预设并发试压，候选输出超过当前最优时立即中止；关闭后使用打包算法"),
                selected: options.auto_block_codec,
                enabled: block_enabled,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.auto_block_codec = !state.vz_options.auto_block_codec;
                state.vz_block_size_note = None;
            },
        ))
        .child(stepper_control_row(
            "vz-search-preset",
            tr!("自动选码预设"),
            tr!("TOP2: LZMA2 + Brotli；TOP4: 再加 LZMA + PPMd；全量: 全部 8 种"),
            step_visual(
                options.search_preset.label(),
                dark,
                options.auto_block_codec,
            ),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.search_preset = state.vz_options.search_preset.previous();
                state.vz_block_size_note = None;
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.search_preset = state.vz_options.search_preset.next();
                state.vz_block_size_note = None;
            },
        ))
        .child(stepper_control_row(
            "vz-archive-codec",
            tr!("打包压缩算法"),
            tr!("默认 Zstd；也用于单算法块与 Stored 块的算法记录"),
            step_visual(options.archive_codec.label(), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.archive_codec = state.vz_options.archive_codec.previous();
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.archive_codec = state.vz_options.archive_codec.next();
            },
        ))
        .child(stepper_control_row(
            "vz-level",
            tr!("压缩等级"),
            tr!("0-9；Zstd 与 Brotli 会映射到各自等价等级"),
            step_visual(options.compression_level.to_string(), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.compression_level = step_preset(
                    &[0_u8, 1, 2, 3, 4, 5, 6, 7, 8, 9],
                    state.vz_options.compression_level,
                    -1,
                );
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.compression_level = step_preset(
                    &[0_u8, 1, 2, 3, 4, 5, 6, 7, 8, 9],
                    state.vz_options.compression_level,
                    1,
                );
            },
        ))
        .child(stepper_control_row(
            "vz-dictionary",
            tr!("字典大小"),
            tr!("用于 LZMA/LZMA2 字典与 PPMd 模型内存"),
            step_visual(format!("{} MiB", options.dictionary_size_mib), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.dictionary_size_mib = step_preset(
                    DICTIONARY_SIZE_PRESETS,
                    state.vz_options.dictionary_size_mib,
                    -1,
                );
                state.vz_options = state.vz_options.normalized();
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.dictionary_size_mib = step_preset(
                    DICTIONARY_SIZE_PRESETS,
                    state.vz_options.dictionary_size_mib,
                    1,
                );
                state.vz_options = state.vz_options.normalized();
            },
        ))
        .child(stepper_control_row(
            "vz-solid-size",
            tr!("固实数据大小"),
            tr!("相邻文件组成固实组的原始数据上限（MiB）"),
            step_visual(format!("{} MiB", options.solid_data_size_mib), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.solid_data_size_mib = step_preset(
                    SOLID_SIZE_PRESETS,
                    state.vz_options.solid_data_size_mib,
                    -1,
                );
                state.vz_options = state.vz_options.normalized();
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.solid_data_size_mib = step_preset(
                    SOLID_SIZE_PRESETS,
                    state.vz_options.solid_data_size_mib,
                    1,
                );
                state.vz_options = state.vz_options.normalized();
            },
        ))
        .child(stepper_control_row(
            "vz-threads",
            tr!("CPU 线程数"),
            tr!("并行压缩块；单块 Zstd/LZMA2 也可使用多线程"),
            step_visual(options.threads.to_string(), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.threads = step_preset(THREAD_PRESETS, state.vz_options.threads, -1);
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.threads = step_preset(THREAD_PRESETS, state.vz_options.threads, 1);
            },
        ))
        .child(stepper_control_row(
            "vz-memory",
            tr!("内存预算"),
            tr!("并发工作线程与字典工作区预算（MiB）"),
            step_visual(format!("{} MiB", options.memory_mib), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.memory_mib = step_preset(MEMORY_PRESETS, state.vz_options.memory_mib, -1);
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.memory_mib = step_preset(MEMORY_PRESETS, state.vz_options.memory_mib, 1);
            },
        ))
        .child(
            small_text(
                tr!("自动选块大小按钮位于新建 VZ 打包页，会真实比较候选块大小的最终归档体积与 3-bit 算法表字节。"),
                9.5,
                440.0,
                p.text_muted,
            )
            .key("vz-auto-size-hint")
            .w_full()
            .max_lines(2),
        )
        .child(divider(dark))
        .child(small_text(tr!("算法专属设置"), 10.2, 620.0, p.text_muted))
        .child(stepper_control_row(
            "vz-lzma-lc",
            "LZMA literal context bits",
            tr!("lc：0-4；与 lp 之和不超过 4"),
            step_visual(options.lzma_lc.to_string(), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.lzma_lc = step_preset(&[0_u8, 1, 2, 3, 4], state.vz_options.lzma_lc, -1);
                state.vz_options = state.vz_options.normalized();
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.lzma_lc = step_preset(&[0_u8, 1, 2, 3, 4], state.vz_options.lzma_lc, 1);
                state.vz_options = state.vz_options.normalized();
            },
        ))
        .child(stepper_control_row(
            "vz-lzma-lp",
            "LZMA literal position bits",
            tr!("lp：0-4；超出 lc + lp 上限时自动收敛"),
            step_visual(options.lzma_lp.to_string(), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.lzma_lp = step_preset(&[0_u8, 1, 2, 3, 4], state.vz_options.lzma_lp, -1);
                state.vz_options = state.vz_options.normalized();
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.lzma_lp = step_preset(&[0_u8, 1, 2, 3, 4], state.vz_options.lzma_lp, 1);
                state.vz_options = state.vz_options.normalized();
            },
        ))
        .child(stepper_control_row(
            "vz-lzma-pb",
            "LZMA position bits",
            tr!("pb：0-4；位置状态上下文位数"),
            step_visual(options.lzma_pb.to_string(), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.lzma_pb = step_preset(&[0_u8, 1, 2, 3, 4], state.vz_options.lzma_pb, -1);
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.lzma_pb = step_preset(&[0_u8, 1, 2, 3, 4], state.vz_options.lzma_pb, 1);
            },
        ))
        .child(stepper_control_row(
            "vz-zstd-window",
            tr!("Zstd 窗口大小"),
            tr!("窗口对数 10-27；越大越耗内存"),
            step_visual(format!("2^{} ({})", options.zstd_window_log, format_bytes(1_u64 << options.zstd_window_log)), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.zstd_window_log = step_preset(
                    ZSTD_WINDOW_LOG_PRESETS,
                    state.vz_options.zstd_window_log,
                    -1,
                );
                state.vz_options = state.vz_options.normalized();
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.zstd_window_log = step_preset(
                    ZSTD_WINDOW_LOG_PRESETS,
                    state.vz_options.zstd_window_log,
                    1,
                );
                state.vz_options = state.vz_options.normalized();
            },
        ))
        .child(stepper_control_row(
            "vz-brotli-window",
            tr!("Brotli 窗口大小"),
            tr!("lgwin 10-24；Brotli 质量由压缩等级映射"),
            step_visual(format!("2^{} ({})", options.brotli_lgwin, format_bytes(1_u64 << options.brotli_lgwin)), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.brotli_lgwin = step_preset(
                    BROTLI_LGWIN_PRESETS,
                    state.vz_options.brotli_lgwin,
                    -1,
                );
                state.vz_options = state.vz_options.normalized();
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.brotli_lgwin = step_preset(
                    BROTLI_LGWIN_PRESETS,
                    state.vz_options.brotli_lgwin,
                    1,
                );
                state.vz_options = state.vz_options.normalized();
            },
        ))
        .child(stepper_control_row(
            "vz-ppmd-order",
            tr!("PPMd 阶数"),
            tr!("2-16；阶数越高上下文越精确"),
            step_visual(options.ppmd_order.to_string(), dark, true),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.ppmd_order = step_preset(&[2_u8, 4, 6, 8, 10, 12, 16], state.vz_options.ppmd_order, -1);
                state.vz_options = state.vz_options.normalized();
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.ppmd_order = step_preset(&[2_u8, 4, 6, 8, 10, 12, 16], state.vz_options.ppmd_order, 1);
                state.vz_options = state.vz_options.normalized();
            },
        ))
        .child(
            small_text(
                tr!("DEFLATE 使用压缩等级；LZ4 与 Snappy 保持内置高速策略。"),
                9.5,
                440.0,
                p.text_muted,
            )
            .w_full()
            .max_lines(2),
        )
        .child(divider(dark))
        .child(small_text(tr!("高级"), 10.2, 620.0, p.text_muted))
        .child(setting_row(
            SettingSpec {
                key: "vz-bcj2-auto",
                role: "switch",
                title: tr!("BCJ2 预处理过滤器"),
                detail: tr!("检测到 PE/ELF/Mach-O 可执行文件时尝试 x86 分支转换；默认打开"),
                selected: options.bcj2_auto,
                enabled: true,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.bcj2_auto = !state.vz_options.bcj2_auto;
            },
        ))
        .child(setting_row(
            SettingSpec {
                key: "vz-extension-sort",
                role: "switch",
                title: tr!("按扩展名排序"),
                detail: tr!("压缩前按扩展名与路径稳定排序，让相似内容进入同一固实组；默认打开"),
                selected: options.extension_sort,
                enabled: true,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.extension_sort = !state.vz_options.extension_sort;
            },
        ))
        .child(setting_row(
            SettingSpec {
                key: "vz-bt4",
                role: "switch",
                title: "Binary Tree 4-byte",
                detail: tr!("LZMA/LZMA2 使用 BT4 匹配器；关闭后改用 HC4；默认打开"),
                selected: options.bt4,
                enabled: true,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.bt4 = !state.vz_options.bt4;
            },
        ))
        .child(setting_row(
            SettingSpec {
                key: "vz-delta-auto",
                role: "switch",
                title: tr!("Delta 过滤器"),
                detail: tr!("检测到音频/视频文件时尝试差分预处理；默认打开"),
                selected: options.delta_auto,
                enabled: true,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.delta_auto = !state.vz_options.delta_auto;
            },
        ))
        .child(stepper_control_row(
            "vz-delta-distance",
            tr!("Delta 距离"),
            tr!("1-256；仅当 Delta 过滤器启用时生效"),
            step_visual(options.delta_distance.to_string(), dark, options.delta_auto),
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.delta_distance = step_preset(
                    DELTA_DISTANCE_PRESETS,
                    state.vz_options.delta_distance,
                    -1,
                );
                state.vz_options = state.vz_options.normalized();
            },
            |state: &mut AppState, _tx: &mut Tx| {
                state.vz_options.delta_distance = step_preset(
                    DELTA_DISTANCE_PRESETS,
                    state.vz_options.delta_distance,
                    1,
                );
                state.vz_options = state.vz_options.normalized();
            },
        ));

    content = content.child(
        small_text(
            trf!(
                "当前打包算法：{codec} · 压缩等级 {level}",
                codec = options.archive_codec.label(),
                level = options.compression_level
            ),
            9.4,
            460.0,
            p.text_muted,
        )
        .key("vz-settings-inline-note")
        .w_full()
        .max_lines(2),
    );
    content
}

fn apply_vz_settings(state: &mut AppState, _tx: &mut Tx) {
    let options = state.vz_options.normalized();
    match app_settings::save_vz_options(&options) {
        Ok(()) => {
            state.vz_options = options;
            state.vz_options_saved = options;
            state.vz_block_size_note = None;
            state.message = Some(Message::success(tr!("VZ 格式设置已保存到当前用户配置")));
        }
        Err(error) => {
            state.message = Some(Message::error(error));
        }
    }
}
fn apply_shell_menu_settings(state: &mut AppState, tx: &mut Tx) {
    if !shell_menu::supported() {
        state.message = Some(Message::error(tr!("当前系统不支持 Windows 右键菜单")));
        return;
    }
    let config = state.shell_menu_config;
    match shell_menu::apply_current_user(config) {
        Ok(()) => {
            state.shell_menu_saved = config;
            state.message = Some(Message::success(if config.enabled {
                tr!("右键菜单配置已应用；资源管理器会读取新配置")
            } else {
                tr!("右键菜单已关闭并移除")
            }));
        }
        Err(error) => state.message = Some(Message::error(error)),
    }
    let _ = tx;
}

fn settings_view(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let tabs = settings_tab_bar(state, dark);
    let subtitle = match state.settings_tab {
        SettingsTab::General => tr!("选择界面语言并立即应用。"),
        SettingsTab::ShellMenu => {
            tr!("管理 Windows 右键菜单。配置只写入当前用户，不需要管理员权限。")
        }
        SettingsTab::Vz => {
            tr!("配置自研 VZ v2 的块策略、打包算法、资源预算与高级过滤器。")
        }
    };
    let scroll = match state.settings_tab {
        SettingsTab::General => language_settings_scroll(state, dark),
        SettingsTab::ShellMenu => shell_settings_scroll(state, dark),
        SettingsTab::Vz => vz_settings_scroll(state, dark),
    };
    let footer = match state.settings_tab {
        SettingsTab::General => language_settings_footer(state, dark),
        SettingsTab::ShellMenu => shell_settings_footer(state, dark),
        SettingsTab::Vz => vz_settings_footer(state, dark),
    };
    let right = match state.settings_tab {
        SettingsTab::General => language_settings_panel(state, dark),
        SettingsTab::ShellMenu => shell_settings_panel(state, dark),
        SettingsTab::Vz => vz_settings_panel(state, dark),
    };

    let left = col()
        .key("settings-main")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .gap(11.0)
        .child(display_text(tr!("设置"), 31.0, p.text))
        .child(tabs)
        .child(small_text(subtitle, 10.8, 420.0, p.text_soft).max_lines(2))
        .child(scroll)
        .child(divider(dark))
        .child(footer);

    row()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(22.0)
        .child(left)
        .child(right)
}

fn settings_tab_bar(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let is_general = state.settings_tab == SettingsTab::General;
    let is_vz = state.settings_tab == SettingsTab::Vz;
    let is_shell = state.settings_tab == SettingsTab::ShellMenu;
    let marker = if is_general {
        state.language.code()
    } else if is_vz {
        "VZ v2"
    } else {
        "HKCU"
    };
    row()
        .key("settings-tabs")
        .role("tablist")
        .label(tr!("设置分区"))
        .w_full()
        .items_center()
        .gap(8.0)
        .child(settings_tab_button(
            "settings-tab-general",
            tr!("通用"),
            is_general,
            dark,
            SettingsTab::General,
        ))
        .child(settings_tab_button(
            "settings-tab-shell",
            tr!("右键菜单"),
            is_shell,
            dark,
            SettingsTab::ShellMenu,
        ))
        .child(settings_tab_button(
            "settings-tab-vz",
            tr!("VZ 格式"),
            is_vz,
            dark,
            SettingsTab::Vz,
        ))
        .child(el().grow(1.0))
        .child(badge(marker, p.text_soft, dark))
}

fn language_option_button(language: Language, current: bool, dark: bool) -> El {
    let p = palette(dark);
    el().key(format!("language-option-{}", language.code()))
        .role("radio")
        .label(trf!("切换到 {language}", language = language.native_name()))
        .checked(current)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .grow(1.0)
        .min_w(0.0)
        .h(40.0)
        .px(12.0)
        .radius(7.0)
        .items_center()
        .justify_center()
        .fill(if current {
            p.accent.alpha(0.12)
        } else {
            Color::TRANSPARENT
        })
        .hover(p.text.alpha(0.05))
        .press(p.text.alpha(0.08))
        .border(1.0, if current { p.accent.alpha(0.5) } else { p.line })
        .focus_ring(1.5, 3.0, p.accent.alpha(0.55))
        .motion(tok::motion::SNAPPY)
        .child(
            small_text(
                language.native_name(),
                11.0,
                if current { 650.0 } else { 520.0 },
                if current { p.accent } else { p.text },
            )
            .max_lines(1),
        )
        .on_press(move |state: &mut AppState, _tx: &mut Tx| state.set_language(language))
}

fn language_settings_scroll(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let mut grid = col().w_full().gap(8.0);
    for pair in Language::ALL.chunks(2) {
        let mut line = row().w_full().items_center().gap(8.0);
        for &language in pair {
            line = line.child(language_option_button(
                language,
                language == state.language,
                dark,
            ));
        }
        grid = grid.child(line);
    }
    col()
        .key("settings-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(18.0)
        .child(small_text(tr!("界面语言"), 10.2, 620.0, p.text_muted))
        .child(
            small_text(
                tr!("选择界面显示语言；切换后立即生效并保存到当前用户配置。"),
                9.6,
                420.0,
                p.text_muted,
            )
            .max_lines(3),
        )
        .child(grid)
        .child(
            small_text(
                tr!("技术名称（ZIP、7Z、VZ、LZMA2、BCJ2 等）保持标准写法。"),
                9.4,
                420.0,
                p.text_muted,
            )
            .max_lines(3),
        )
}

fn language_settings_footer(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    row()
        .w_full()
        .items_center()
        .gap(10.0)
        .child(
            small_text(
                tr!("语言设置会立即应用到全部界面与状态栏。"),
                10.4,
                480.0,
                p.text_muted,
            )
            .key("language-settings-footer-note")
            .grow(1.0)
            .min_w(0.0)
            .max_lines(2),
        )
        .child(badge(state.language.code(), p.text_soft, dark))
}

fn language_settings_panel(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let language = state.language;
    let direction = if language.is_rtl() {
        tr!("从右到左")
    } else {
        tr!("从左到右")
    };
    col()
        .key("settings-panel")
        .w(SIDE_PANEL_WIDTH)
        .h_full()
        .min_h(0.0)
        .padding(18.0)
        .gap(11.0)
        .fill(p.panel_alt)
        .corners(PANEL_CORNERS)
        .border(1.0, p.line)
        .child(panel_heading(
            tr!("语言"),
            language.code(),
            p.text_soft,
            dark,
        ))
        .child(divider(dark))
        .child(info_line(
            tr!("当前语言"),
            format!("{} · {}", language.native_name(), language.code()),
            dark,
            true,
        ))
        .child(info_line(
            tr!("支持语言"),
            tr!("10 种语言").into(),
            dark,
            false,
        ))
        .child(info_line(tr!("文本方向"), direction.into(), dark, false))
        .child(info_line(
            tr!("保存位置"),
            tr!("当前用户配置").into(),
            dark,
            false,
        ))
        .child(el().grow(1.0))
        .child(
            small_text(
                tr!("界面翻译与技术文案均随语言包本地加载，不使用在线翻译服务。"),
                9.8,
                420.0,
                p.text_muted,
            )
            .key("language-settings-note")
            .w_full()
            .max_lines(5),
        )
}

fn shell_settings_scroll(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let config = state.shell_menu_config;
    col()
        .key("settings-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(9.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(18.0)
        .child(setting_row(
            SettingSpec {
                key: "shell-menu-enabled",
                role: "switch",
                title: tr!("启用 VoidZip 右键菜单"),
                detail: tr!("在 Windows 10/11 文件与文件夹右键菜单中显示 VoidZip 子菜单"),
                selected: config.enabled,
                enabled: true,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell_menu_config.enabled = !state.shell_menu_config.enabled;
            },
        ))
        .child(small_text(tr!("子菜单命令"), 10.2, 620.0, p.text_muted))
        .child(setting_row(
            SettingSpec {
                key: "shell-menu-open-ui",
                role: "checkbox",
                title: tr!("打开压缩界面"),
                detail: tr!("打开 VoidZip 打包页并预填所选内容"),
                selected: config.open_interface,
                enabled: config.enabled,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell_menu_config.open_interface = !state.shell_menu_config.open_interface;
            },
        ))
        .child(setting_row(
            SettingSpec {
                key: "shell-menu-zip",
                role: "checkbox",
                title: tr!("压缩为 ZIP"),
                detail: tr!("直接在所选位置创建标准 ZIP 压缩包"),
                selected: config.compress_zip,
                enabled: config.enabled,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell_menu_config.compress_zip = !state.shell_menu_config.compress_zip;
            },
        ))
        .child(setting_row(
            SettingSpec {
                key: "shell-menu-7z",
                role: "checkbox",
                title: tr!("压缩为 7Z"),
                detail: tr!("直接在所选位置创建标准 7Z 压缩包"),
                selected: config.compress_7z,
                enabled: config.enabled,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell_menu_config.compress_7z = !state.shell_menu_config.compress_7z;
            },
        ))
        .child(setting_row(
            SettingSpec {
                key: "shell-menu-min",
                role: "checkbox",
                title: tr!("压缩为最小"),
                detail: tr!("分别评估 ZIP、7Z 与 VZ 自动择优结果，保留更小的文件"),
                selected: config.compress_minimum,
                enabled: config.enabled,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell_menu_config.compress_minimum =
                    !state.shell_menu_config.compress_minimum;
            },
        ))
}

fn shell_settings_footer(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let config = state.shell_menu_config;
    let dirty = config != state.shell_menu_saved;
    let invalid = config.enabled && !config.has_commands();
    row()
        .w_full()
        .items_center()
        .gap(10.0)
        .child(
            text(if invalid {
                tr!("至少需要启用一个子菜单命令")
            } else if dirty {
                tr!("当前修改尚未应用")
            } else if !shell_menu::supported() {
                tr!("当前系统不支持右键菜单集成")
            } else if state.shell_menu_saved.enabled {
                tr!("资源管理器会读取当前配置")
            } else {
                tr!("右键菜单当前处于关闭状态")
            })
            .font(TextStyle::new(
                10.4,
                if invalid || dirty { 560.0 } else { 480.0 },
            ))
            .color(if invalid {
                p.danger
            } else if dirty {
                p.accent
            } else {
                p.text_muted
            })
            .key("shell-settings-footer-note")
            .grow(1.0)
            .min_w(0.0)
            .max_lines(2),
        )
        .child(secondary_button(
            "shell-menu-open-folder",
            tr!("打开应用目录"),
            dark,
            !shell_menu::supported(),
            |state: &mut AppState, tx: &mut Tx| match shell_menu::application_directory() {
                Ok(path) => {
                    if let Err(error) = tx.reveal_path(path) {
                        state.message = Some(Message::error(error.to_string()));
                    }
                }
                Err(error) => state.message = Some(Message::error(error)),
            },
        ))
        .child(primary_button(
            "shell-menu-apply",
            tr!("应用配置"),
            dark,
            invalid || !shell_menu::supported(),
            |state: &mut AppState, tx: &mut Tx| apply_shell_menu_settings(state, tx),
        ))
}

fn shell_settings_panel(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let config = state.shell_menu_config;
    let dirty = config != state.shell_menu_saved;
    let visible_command_count = if config.enabled {
        config.command_count()
    } else {
        0
    };
    let (status, status_color) = if dirty {
        (tr!("待应用"), p.accent)
    } else if state.shell_menu_saved.enabled {
        (tr!("已启用"), p.success)
    } else {
        (tr!("未启用"), p.text_soft)
    };

    col()
        .key("settings-panel")
        .w(SIDE_PANEL_WIDTH)
        .h_full()
        .min_h(0.0)
        .padding(18.0)
        .gap(11.0)
        .fill(p.panel_alt)
        .corners(PANEL_CORNERS)
        .border(1.0, p.line)
        .child(panel_heading(tr!("集成状态"), status, status_color, dark))
        .child(divider(dark))
        .child(info_line(
            tr!("支持系统"),
            "Windows 10 / 11".into(),
            dark,
            false,
        ))
        .child(info_line(
            tr!("作用范围"),
            tr!("当前用户").into(),
            dark,
            false,
        ))
        .child(info_line(tr!("注册位置"), "HKCU".into(), dark, false))
        .child(info_line(
            tr!("可见命令"),
            format!("{} / 4", visible_command_count),
            dark,
            visible_command_count > 0,
        ))
        .child(el().grow(1.0))
        .child(
            small_text(
                tr!("修改后点击“应用配置”才会写入注册表。关闭总开关会移除 VoidZip 菜单。"),
                9.8,
                420.0,
                p.text_muted,
            )
            .key("settings-note")
            .w_full()
            .max_lines(4),
        )
}

fn vz_settings_scroll(state: &AppState, dark: bool) -> El {
    col()
        .key("settings-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(9.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(18.0)
        .child(vz_settings_content(state, dark))
}

fn vz_settings_footer(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let dirty = state.vz_options.normalized() != state.vz_options_saved.normalized();
    row()
        .w_full()
        .items_center()
        .gap(10.0)
        .child(
            text(if dirty {
                tr!("当前修改尚未保存")
            } else {
                tr!("VZ 配置会用于新建与“压缩为最小”")
            })
            .font(TextStyle::new(10.4, if dirty { 560.0 } else { 480.0 }))
            .color(if dirty { p.accent } else { p.text_muted })
            .key("vz-settings-footer-note")
            .grow(1.0)
            .min_w(0.0)
            .max_lines(2),
        )
        .child(secondary_button(
            "vz-settings-open-create",
            tr!("去创建 VZ"),
            dark,
            false,
            |state: &mut AppState, _tx: &mut Tx| {
                state.screen = Screen::Create;
                state.create_format = ArchiveFormat::Vz;
            },
        ))
        .child(primary_button(
            "vz-settings-apply",
            tr!("保存配置"),
            dark,
            false,
            |state: &mut AppState, tx: &mut Tx| apply_vz_settings(state, tx),
        ))
}

fn vz_settings_panel(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let options = state.vz_options.normalized();
    let dirty = options != state.vz_options_saved.normalized();
    let (status, status_color) = if dirty {
        (tr!("待保存"), p.accent)
    } else {
        (tr!("已就绪"), p.success)
    };
    let raw_bound = if options.block_enabled {
        options.block_size_bytes().min(options.solid_size_bytes())
    } else {
        options.solid_size_bytes()
    };
    let workers = options.effective_workers(raw_bound);
    let block_policy = if options.block_enabled {
        if options.auto_block_codec {
            trf!("{preset} 并发选码", preset = options.search_preset.label())
        } else {
            tr!("固定算法").into()
        }
    } else {
        tr!("关闭块").into()
    };
    let filter_summary = match (options.bcj2_auto, options.delta_auto) {
        (true, true) => "BCJ2 + Delta",
        (true, false) => "BCJ2",
        (false, true) => "Delta",
        (false, false) => tr!("关闭"),
    };

    let details = col()
        .key("vz-settings-summary-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(9.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(14.0)
        .child(info_line(tr!("容器版本"), "VZ v2".into(), dark, false))
        .child(info_line(
            tr!("算法记录"),
            tr!("3 bit / 块").into(),
            dark,
            true,
        ))
        .child(info_line(
            tr!("打包算法"),
            options.archive_codec.label().into(),
            dark,
            !options.block_enabled || !options.auto_block_codec,
        ))
        .child(info_line(tr!("块策略"), block_policy, dark, true))
        .child(info_line(
            tr!("自动预设"),
            trf!(
                "{preset} · {count} 候选",
                preset = options.search_preset.label(),
                count = options.search_preset.codecs().len()
            ),
            dark,
            options.block_enabled && options.auto_block_codec,
        ))
        .child(info_line(
            tr!("块大小"),
            if options.block_enabled {
                format!("{} MiB", options.block_size_mib)
            } else {
                tr!("按固实组").into()
            },
            dark,
            false,
        ))
        .child(info_line(
            tr!("固实数据"),
            format!("{} MiB", options.solid_data_size_mib),
            dark,
            false,
        ))
        .child(info_line(
            tr!("字典大小"),
            format!("{} MiB", options.dictionary_size_mib),
            dark,
            false,
        ))
        .child(info_line(
            tr!("压缩等级"),
            options.compression_level.to_string(),
            dark,
            false,
        ))
        .child(info_line(
            tr!("CPU 线程"),
            format!("{}", options.threads),
            dark,
            false,
        ))
        .child(info_line(
            tr!("实际并行"),
            trf!("{workers} 工作线程", workers = workers),
            dark,
            true,
        ))
        .child(info_line(
            tr!("内存预算"),
            format!("{} MiB", options.memory_mib),
            dark,
            false,
        ))
        .child(info_line(
            tr!("过滤候选"),
            filter_summary.into(),
            dark,
            false,
        ))
        .child(info_line(
            tr!("BT4 匹配器"),
            if options.bt4 { tr!("开启") } else { "HC4" }.into(),
            dark,
            false,
        ));

    col().key("settings-panel")
        .w(SIDE_PANEL_WIDTH)
        .h_full()
        .min_h(0.0)
        .padding(18.0)
        .gap(11.0)
        .fill(p.panel_alt)
        .corners(PANEL_CORNERS)
        .border(1.0, p.line)
        .child(panel_heading(tr!("VZ 概览"), status, status_color, dark))
        .child(divider(dark))
        .child(details)
        .child(
            small_text(
                tr!("修改会同步到新建页。点击“保存配置”写入当前用户 JSON 配置；自动块大小按钮在新建 VZ 时可用。"),
                9.8,
                420.0,
                p.text_muted,
            )
            .key("vz-settings-note")
            .w_full()
            .max_lines(5),
        )
}
fn status_bar(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let (message, color) = if let Some(message) = &state.message {
        match message.tone {
            MessageTone::Info => (message.text.clone(), p.text_muted),
            MessageTone::Success => (message.text.clone(), p.success),
            MessageTone::Error => (tr!("操作未完成").into(), p.danger),
        }
    } else if state.busy {
        let dots = ".".repeat((state.spinner_step % 4) as usize);
        (
            format!(
                "{}{}",
                state.task_label.as_deref().unwrap_or(tr!("处理中")),
                dots
            ),
            p.accent,
        )
    } else {
        (tr!("就绪").into(), p.text_muted)
    };

    let mut left = row()
        .items_center()
        .gap(8.0)
        .grow(1.0)
        .child(
            el().size(5.0, 5.0)
                .radius(2.5)
                .fill(if state.busy { p.accent } else { color }),
        )
        .child(
            text(message)
                .key("status-message")
                .font(TextStyle::new(10.4, 440.0))
                .color(color)
                .truncate(),
        );
    if state.last_output.is_some() {
        left = left.child(
            el().key("reveal-output")
                .role("button")
                .label(tr!("显示输出位置"))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(6.0)
                .py(2.0)
                .radius(3.0)
                .hover(p.text.alpha(0.04))
                .focus_ring(1.0, 2.0, p.accent.alpha(0.55))
                .child(micro_text(tr!("显示位置"), p.accent))
                .on_press(|state: &mut AppState, tx: &mut Tx| {
                    if let Some(path) = &state.last_output {
                        let target = if path.is_dir() {
                            path.clone()
                        } else {
                            path.parent().unwrap_or(path).to_owned()
                        };
                        if let Err(error) = tx.reveal_path(target) {
                            state.message = Some(Message::error(error.to_string()));
                        }
                    }
                }),
        );
    }

    row()
        .key("status-bar")
        .w_full()
        .h(27.0)
        .items_center()
        .gap(10.0)
        .px(2.0)
        .child(left)
        .child(micro_text(
            tr!("本地处理 / ZIP / 7Z / RAR / VZ"),
            p.text_muted,
        ))
}

fn view(state: &AppState, cx: &mut Cx<AppState>) -> El {
    i18n::set_active(state.language);
    let dark = cx.system_dark();
    let p = palette(dark);

    let content_view = match state.screen {
        Screen::Browse => {
            if state.busy && state.summary.is_none() {
                loading_browse(dark)
            } else {
                match &state.summary {
                    Some(summary) => archive_view(state, summary, dark),
                    None => empty_browse(dark, state.drop_active),
                }
            }
        }
        Screen::Create => create_view(state, dark),
        Screen::Settings => settings_view(state, dark),
    };
    let content = col()
        .key("content-area")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(content_view);

    let mut shell = col()
        .key("shell")
        .w_full()
        .h_full()
        .padding(18.0)
        .gap(14.0)
        .fill(p.surface)
        .corners(PANEL_CORNERS)
        .border(1.0, p.line)
        .child(top_bar(state, dark));

    if let Some(message) = state
        .message
        .as_ref()
        .filter(|message| matches!(message.tone, MessageTone::Error))
    {
        shell = shell.child(error_banner(message, dark));
    }

    shell = shell
        .child(content)
        .child(status_bar(state, dark))
        .on_drop_hover(|state: &mut AppState, over, _tx: &mut Tx| state.drop_active = over)
        .on_drop_files(|state: &mut AppState, files, _tx: &mut Tx| state.handle_drop(files));

    let mut root = col().w_full().h_full().padding(10.0).fill(p.bg);
    root = root.child(
        el().key("ambient-ring-large")
            .absolute(760.0, -510.0)
            .size(820.0, 820.0)
            .radius(410.0)
            .fill(Color::TRANSPARENT)
            .border(1.0, p.accent.alpha(0.045)),
    );
    root = root.child(
        el().key("ambient-ring-small")
            .absolute(870.0, -300.0)
            .size(500.0, 500.0)
            .radius(250.0)
            .fill(Color::TRANSPARENT)
            .border(1.0, p.line),
    );
    let root = if state.language.is_rtl() {
        root.dir(Direction::Rtl)
    } else {
        root.dir(Direction::Ltr)
    };
    root.child(shell)
}

fn demo_summary() -> ArchiveSummary {
    let names = [
        ("project/src/main.rs", 18_420_u64, true),
        ("project/src/ui.rs", 42_118, true),
        ("project/assets/readme.md", 8_104, true),
        ("project/assets/banner.png", 286_720, true),
        ("project/Cargo.toml", 1_942, true),
        ("project/LICENSE", 1_079, true),
    ];
    let entries = names
        .into_iter()
        .map(|(path, size, file)| voidzip::archive::ArchiveEntry {
            path: path.into(),
            size,
            compressed_size: file.then_some((size as f64 * 0.63) as u64),
            is_dir: !file,
            encrypted: false,
        })
        .chain([voidzip::archive::ArchiveEntry {
            path: "project/".into(),
            size: 0,
            compressed_size: None,
            is_dir: true,
            encrypted: false,
        }])
        .collect::<Vec<_>>();
    let file_count = entries.iter().filter(|entry| !entry.is_dir).count();
    let total_size = entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.size)
        .sum();
    let compressed_size = entries
        .iter()
        .filter_map(|entry| entry.compressed_size)
        .sum();
    ArchiveSummary {
        format: ArchiveFormat::Zip,
        file_name: "voidzip-demo.zip".into(),
        archive_size: 242_918,
        entry_count: entries.len(),
        file_count,
        total_size,
        compressed_size: Some(compressed_size),
        entries,
    }
}

fn app_spec() -> AppSpec<AppState> {
    AppSpec::<AppState> {
        min_size: Some((960.0, 640.0)),
        families: (SANS_FAMILIES, MONO_FAMILIES),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        scenes: &[
            ("empty", |_| {}),
            ("archive", |state| {
                state.archive_path = Some(PathBuf::from("D:/Projects/voidzip-demo.zip"));
                state.summary = Some(demo_summary());
                state.screen = Screen::Browse;
                state.message = Some(Message::success(tr!("压缩包已载入")));
            }),
            ("create", |state| {
                state.screen = Screen::Create;
                state.create_inputs = vec![
                    PathBuf::from("D:/Projects/voidzip/src"),
                    PathBuf::from("D:/Projects/voidzip/Cargo.toml"),
                    PathBuf::from("D:/Projects/voidzip/README.md"),
                ];
                state.create_format = ArchiveFormat::SevenZ;
            }),
            ("busy", |state| {
                state.archive_path = Some(PathBuf::from("D:/Projects/voidzip-demo.zip"));
                state.summary = Some(demo_summary());
                state.busy = true;
                state.task_label = Some(tr!("正在解压文件").into());
                state.spinner_step = 2;
            }),
            ("loading", |state| {
                state.busy = true;
                state.task_label = Some(tr!("正在读取压缩包").into());
                state.spinner_step = 2;
            }),
            ("error", |state| {
                state.archive_path = Some(PathBuf::from("D:/Projects/broken-archive.zip"));
                state.summary = Some(demo_summary());
                state.message = Some(Message::error(tr!(
                    "无法读取压缩包：文件已损坏或扩展名与内容不匹配"
                )));
            }),
            ("settings-general", |state| {
                state.screen = Screen::Settings;
                state.settings_tab = SettingsTab::General;
            }),
            ("settings", |state| {
                state.screen = Screen::Settings;
                state.shell_menu_config = shell_menu::ShellMenuConfig {
                    enabled: true,
                    compress_zip: false,
                    ..shell_menu::ShellMenuConfig::default()
                };
                state.shell_menu_saved = shell_menu::ShellMenuConfig {
                    enabled: true,
                    ..shell_menu::ShellMenuConfig::default()
                };
            }),
            ("settings-off", |state| {
                state.screen = Screen::Settings;
                state.shell_menu_config = shell_menu::ShellMenuConfig::default();
                state.shell_menu_saved = state.shell_menu_config;
            }),
            ("create-auto", |state| {
                state.screen = Screen::Create;
                state.create_format = ArchiveFormat::Zip;
                state.auto_compress = true;
                state.create_inputs = vec![
                    PathBuf::from("D:/Projects/voidzip/src"),
                    PathBuf::from("D:/Projects/voidzip/Cargo.toml"),
                    PathBuf::from("D:/Projects/voidzip/README.md"),
                ];
            }),
            ("create-vz", |state| {
                state.screen = Screen::Create;
                state.create_format = ArchiveFormat::Vz;
                state.create_inputs = vec![
                    PathBuf::from("D:/Projects/voidzip/src"),
                    PathBuf::from("D:/Projects/voidzip/Cargo.toml"),
                    PathBuf::from("D:/Projects/voidzip/README.md"),
                ];
                state.vz_block_size_note =
                    Some(tr!("已比较 4 个候选 · 3 块 · 3-bit 算法表 2 B").into());
            }),
            ("settings-vz", |state| {
                state.screen = Screen::Settings;
                state.settings_tab = SettingsTab::Vz;
                state.vz_options.block_size_mib = 8;
                state.vz_options.dictionary_size_mib = 32;
                state.vz_options_saved = state.vz_options;
            }),
            ("create-long", |state| {
                state.screen = Screen::Create;
                state.create_format = ArchiveFormat::Zip;
                state.create_inputs = (1..=18)
                    .map(|index| {
                        PathBuf::from(format!(
                            "D:/Projects/voidzip/releases/assets/very-long-folder-name-{index}/artifact-with-a-long-name-{index}.tar.gz"
                        ))
                    })
                    .collect();
            }),
        ],
        ..AppSpec::new("VoidZip", WINDOW_SIZE, AppState::new, view)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellAction {
    OpenInterface,
    CompressZip,
    CompressSevenZ,
    CompressMinimum,
}

impl ShellAction {
    fn from_arg(value: &str) -> Option<Self> {
        match value {
            "--compress" | "--compress-ui" => Some(Self::OpenInterface),
            "--compress-zip" => Some(Self::CompressZip),
            "--compress-7z" => Some(Self::CompressSevenZ),
            "--compress-min" => Some(Self::CompressMinimum),
            _ => None,
        }
    }
}

fn shell_output_location(inputs: &[PathBuf]) -> (PathBuf, String) {
    let first = inputs.first().expect("at least one selected path");
    let parent = first
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let base_name = if inputs.len() == 1 {
        if first.is_dir() {
            first.file_name()
        } else {
            first.file_stem().or_else(|| first.file_name())
        }
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".into())
    } else {
        parent
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "archive".into())
    };
    (parent, base_name)
}

fn unique_archive_path(parent: &Path, base_name: &str, format: ArchiveFormat) -> PathBuf {
    let first = parent.join(format!("{base_name}.{}", format.extension()));
    if !first.exists() {
        return first;
    }
    for index in 2.. {
        let candidate = parent.join(format!("{base_name} ({index}).{}", format.extension()));
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("an unused archive path always exists")
}

fn state_from_shell_args(args: &[std::ffi::OsString]) -> Option<AppState> {
    let (index, action) = args.iter().enumerate().find_map(|(index, arg)| {
        ShellAction::from_arg(&arg.to_string_lossy()).map(|action| (index, action))
    })?;
    let paths: Vec<PathBuf> = args.iter().skip(index + 1).map(PathBuf::from).collect();
    let mut state = AppState::new();
    state.add_inputs(paths);
    state.screen = Screen::Create;
    if state.create_inputs.is_empty() {
        state.message = Some(Message::error(tr!("右键菜单没有传入选中的文件或文件夹")));
        return Some(state);
    }

    match action {
        ShellAction::OpenInterface => {
            state.message = Some(Message::info(i18n::format(
                state.language,
                "已从右键菜单添加 {count} 个项目",
                &[("count", state.create_inputs.len().to_string())],
            )));
        }
        ShellAction::CompressZip => {
            let (parent, base_name) = shell_output_location(&state.create_inputs);
            let destination = unique_archive_path(&parent, &base_name, ArchiveFormat::Zip);
            state.create_format = ArchiveFormat::Zip;
            state.pending_task = Some(Task::Create {
                format: ArchiveFormat::Zip,
                inputs: state.create_inputs.clone(),
                destination,
                policy: CompressionPolicy::Standard,
            });
        }
        ShellAction::CompressSevenZ => {
            let (parent, base_name) = shell_output_location(&state.create_inputs);
            let destination = unique_archive_path(&parent, &base_name, ArchiveFormat::SevenZ);
            state.create_format = ArchiveFormat::SevenZ;
            state.pending_task = Some(Task::Create {
                format: ArchiveFormat::SevenZ,
                inputs: state.create_inputs.clone(),
                destination,
                policy: CompressionPolicy::Standard,
            });
        }
        ShellAction::CompressMinimum => {
            let (parent, base_name) = shell_output_location(&state.create_inputs);
            state.create_format = ArchiveFormat::SevenZ;
            state.auto_compress = true;
            state.pending_task = Some(Task::CreateMinimum {
                inputs: state.create_inputs.clone(),
                parent,
                base_name,
                vz_options: state.vz_options,
            });
        }
    }
    Some(state)
}
fn run_app(initial_state: Option<AppState>) {
    let app = App::new(app_spec())
        .on_open_files(|state: &mut AppState, files, _| state.handle_drop(files));
    if let Some(state) = initial_state {
        app.with_state(state).args(Vec::<String>::new()).run();
    } else {
        app.run();
    }
}

fn main() {
    i18n::set_active(app_settings::load_language());
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();

    if let Some(exit_code) = cli::try_run(&args) {
        std::process::exit(exit_code);
    }

    rune::set_app_id("dev.voidzip.app");

    #[cfg(windows)]
    {
        if args
            .iter()
            .any(|arg| arg.to_string_lossy() == "--install-shell-menu")
        {
            match shell_menu::install_current_user() {
                Ok(()) => println!("{}", tr!("VoidZip 右键菜单已启用。")),
                Err(error) => {
                    eprintln!("{}", trf!("启用右键菜单失败：{error}", error = error));
                    std::process::exit(1);
                }
            }
            return;
        }
        if args
            .iter()
            .any(|arg| arg.to_string_lossy() == "--uninstall-shell-menu")
        {
            match shell_menu::uninstall_current_user() {
                Ok(()) => println!("{}", tr!("VoidZip 右键菜单已移除。")),
                Err(error) => {
                    eprintln!("{}", trf!("移除右键菜单失败：{error}", error = error));
                    std::process::exit(1);
                }
            }
            return;
        }
        if let Some(state) = state_from_shell_args(&args) {
            run_app(Some(state));
            return;
        }
    }

    run_app(None);
}
#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> rune::Runtime<AppState> {
        use rune::Env;
        let mut runtime =
            rune::Runtime::new(AppState::new(), view, WINDOW_SIZE, Env::new(true, 1.0));
        runtime.frame(0.0);
        runtime
    }

    fn runtime_at(size: (f32, f32), text_scale: f32) -> rune::Runtime<AppState> {
        use rune::Env;
        let mut runtime = rune::Runtime::new(AppState::new(), view, size, Env::new(true, 1.0));
        runtime.set_system_text_scale(text_scale);
        runtime.frame(0.0);
        runtime
    }

    fn rect(runtime: &rune::Runtime<AppState>, key: &str) -> [f32; 4] {
        runtime
            .presented(key)
            .unwrap_or_else(|| panic!("missing layout key {key}"))
            .0
    }

    fn assert_within(runtime: &rune::Runtime<AppState>, child_key: &str, parent_key: &str) {
        let child = rect(runtime, child_key);
        let parent = rect(runtime, parent_key);
        let epsilon = 0.75;
        assert!(
            child[0] >= parent[0] - epsilon
                && child[1] >= parent[1] - epsilon
                && child[0] + child[2] <= parent[0] + parent[2] + epsilon
                && child[1] + child[3] <= parent[1] + parent[3] + epsilon,
            "{child_key} {child:?} must stay inside {parent_key} {parent:?}"
        );
    }

    #[test]
    fn shell_actions_create_the_expected_tasks() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("report.txt");
        std::fs::write(&file, b"report").unwrap();
        let arg = |flag: &str| {
            [
                std::ffi::OsString::from(flag),
                file.clone().into_os_string(),
            ]
        };

        let open_ui = state_from_shell_args(&arg("--compress-ui")).unwrap();
        assert_eq!(open_ui.screen, Screen::Create);
        assert!(open_ui.pending_task.is_none());

        let zip = state_from_shell_args(&arg("--compress-zip")).unwrap();
        assert!(matches!(
            zip.pending_task,
            Some(Task::Create {
                format: ArchiveFormat::Zip,
                policy: CompressionPolicy::Standard,
                ..
            })
        ));

        let sevenz = state_from_shell_args(&arg("--compress-7z")).unwrap();
        assert!(matches!(
            sevenz.pending_task,
            Some(Task::Create {
                format: ArchiveFormat::SevenZ,
                policy: CompressionPolicy::Standard,
                ..
            })
        ));

        let minimum = state_from_shell_args(&arg("--compress-min")).unwrap();
        assert!(matches!(
            minimum.pending_task,
            Some(Task::CreateMinimum { .. })
        ));
    }

    #[test]
    fn minimum_action_compares_formats_and_creates_a_valid_archive() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("report.txt");
        std::fs::write(&file, b"voidzip report ".repeat(2048)).unwrap();
        let outcome = create_minimum_archive(
            &[file],
            temp.path(),
            "report",
            &VzOptions::default(),
            Language::ZhCn,
        )
        .unwrap();
        let TaskOutcome::Created {
            path,
            summary,
            algorithm,
        } = outcome
        else {
            panic!("minimum action must create an archive");
        };
        assert!(path.is_file());
        assert!(matches!(
            summary.format,
            ArchiveFormat::Zip | ArchiveFormat::SevenZ | ArchiveFormat::Vz
        ));
        assert!(algorithm.contains(" · "));
        assert!(open_archive(path).is_ok());
    }

    #[test]
    fn redesigned_navigation_switches_workspaces() {
        let mut runtime = runtime();
        let (x, y) = runtime.find("nav-build").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.screen, Screen::Create);

        let (x, y) = runtime.find("nav-archive").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.screen, Screen::Browse);
    }

    #[test]
    fn language_switch_updates_ui_and_message_immediately() {
        let mut runtime = runtime();
        runtime.update(|state, _| {
            state.screen = Screen::Settings;
            state.settings_tab = SettingsTab::General;
        });
        runtime.frame(1.0 / 60.0);

        let (x, y) = runtime.find("language-option-es").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.language, Language::Es);
        assert_eq!(
            runtime.state.message.as_ref().unwrap().text,
            "Idioma de la interfaz actualizado y guardado"
        );
        assert!(runtime.find("settings-tab-general").is_some());

        let (x, y) = runtime.find("language-option-ar").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(3.0 / 60.0);
        assert_eq!(runtime.state.language, Language::Ar);
        assert_eq!(i18n::active(), Language::Ar);
        assert!(runtime.find("settings-panel").is_some());
    }

    #[test]
    fn all_languages_render_without_fixed_overflow_at_minimum_window() {
        let mut runtime = runtime_at((960.0, 640.0), 1.25);
        let mut clock = 0.0_f64;
        for (index, language) in Language::ALL.into_iter().enumerate() {
            runtime.update(|state, _| {
                state.language = language;
                state.screen = Screen::Create;
                state.settings_tab = SettingsTab::General;
                state.create_format = ArchiveFormat::Vz;
                state.create_inputs = vec![
                    PathBuf::from("D:/Projects/voidzip/src"),
                    PathBuf::from("D:/Projects/voidzip/Cargo.toml"),
                    PathBuf::from("D:/Projects/voidzip/README.md"),
                ];
                state.archive_path = Some(PathBuf::from("D:/Projects/voidzip-demo.zip"));
                state.summary = Some(demo_summary());
                state.message = Some(Message::success(i18n::t(language, "压缩包已载入")));
                state.vz_block_size_note =
                    Some(i18n::t(language, "已比较 4 个候选 · 3 块 · 3-bit 算法表 2 B").to_owned());
                state.busy = false;
            });

            clock += 0.1;
            runtime.frame(clock);
            assert_within(&runtime, "top-bar", "shell");
            assert_within(&runtime, "open-archive-top", "top-bar");
            assert_within(&runtime, "build-main", "content-area");
            assert_within(&runtime, "build-header", "build-main");
            assert_within(&runtime, "build-title", "build-header");
            assert_within(&runtime, "build-actions", "build-header");
            assert_within(&runtime, "add-files", "build-header");
            assert_within(&runtime, "add-folder", "build-header");
            assert_within(&runtime, "clear-inputs", "build-header");
            assert_within(&runtime, "build-scroll", "build-settings");
            assert_within(&runtime, "panel-badge", "build-settings");
            assert_within(&runtime, "create-confirm", "build-settings");
            assert_within(&runtime, "create-footer-note", "build-settings");
            assert_within(&runtime, "status-message", "status-bar");

            runtime.update(|state, _| state.screen = Screen::Browse);
            clock += 0.1;
            runtime.frame(clock);
            assert_within(&runtime, "summary-panel", "content-area");
            assert_within(&runtime, "summary-scroll", "summary-panel");
            assert_within(&runtime, "extract-quick", "summary-panel");
            assert_within(&runtime, "extract-choose", "summary-panel");
            assert_within(&runtime, "archive-main", "content-area");

            runtime.update(|state, _| {
                state.screen = Screen::Settings;
                state.settings_tab = SettingsTab::General;
            });
            clock += 0.1;
            runtime.frame(clock);
            assert_within(&runtime, "settings-main", "content-area");
            assert_within(&runtime, "settings-tabs", "settings-main");
            assert_within(&runtime, "settings-scroll", "settings-main");
            assert_within(&runtime, "settings-panel", "content-area");
            assert_within(&runtime, "language-settings-footer-note", "settings-main");
            assert_within(&runtime, "language-option-zh-CN", "settings-scroll");
            assert_within(&runtime, "language-settings-note", "settings-panel");
            assert_within(&runtime, "panel-badge", "settings-panel");
            assert_within(&runtime, "status-bar", "shell");

            runtime.update(|state, _| state.settings_tab = SettingsTab::ShellMenu);
            clock += 0.1;
            runtime.frame(clock);
            assert_within(&runtime, "settings-tab-shell", "settings-main");
            assert_within(&runtime, "settings-scroll", "settings-main");
            assert_within(&runtime, "shell-menu-apply", "settings-main");
            assert_within(&runtime, "shell-settings-footer-note", "settings-main");
            assert_within(&runtime, "settings-note", "settings-panel");
            assert_within(&runtime, "panel-badge", "settings-panel");

            runtime.update(|state, _| state.settings_tab = SettingsTab::Vz);
            clock += 0.1;
            runtime.frame(clock);
            assert_within(&runtime, "settings-tab-vz", "settings-main");
            assert_within(&runtime, "settings-scroll", "settings-main");
            assert_within(&runtime, "vz-settings-apply", "settings-main");
            assert_within(&runtime, "vz-settings-footer-note", "settings-main");
            assert_within(&runtime, "vz-settings-note", "settings-panel");
            assert_within(&runtime, "vz-settings-summary-scroll", "settings-panel");
            assert_within(&runtime, "panel-badge", "settings-panel");

            let _ = index;
        }
    }

    #[test]
    fn minimum_window_and_large_text_have_no_fixed_element_overflow() {
        let mut runtime = runtime_at((960.0, 640.0), 1.25);
        runtime.update(|state, _| {
            state.screen = Screen::Create;
            state.create_format = ArchiveFormat::Zip;
            state.auto_compress = true;
            state.create_inputs = vec![
                PathBuf::from("D:/Projects/voidzip/src"),
                PathBuf::from("D:/Projects/voidzip/Cargo.toml"),
                PathBuf::from("D:/Projects/voidzip/README.md"),
            ];
        });
        runtime.frame(1.0 / 60.0);

        assert_within(&runtime, "top-bar", "shell");
        assert_within(&runtime, "open-archive-top", "top-bar");
        assert!(runtime.find("new-archive-top").is_none());
        assert_within(&runtime, "content-area", "shell");
        assert_within(&runtime, "status-bar", "shell");
        assert_within(&runtime, "build-main", "content-area");
        assert_within(&runtime, "build-settings", "content-area");
        assert_within(&runtime, "build-header", "build-main");
        assert_within(&runtime, "build-title", "build-header");
        assert_within(&runtime, "build-actions", "build-header");
        assert_within(&runtime, "add-files", "build-header");
        assert_within(&runtime, "add-folder", "build-header");
        assert_within(&runtime, "clear-inputs", "build-header");
        assert_within(&runtime, "build-scroll", "build-settings");
        assert_within(&runtime, "panel-badge", "build-settings");
        assert_within(&runtime, "auto-compress", "build-scroll");
        assert_within(&runtime, "auto-compress-switch", "auto-compress");
        assert_within(&runtime, "create-confirm", "build-settings");
        assert_within(&runtime, "create-footer-note", "build-settings");
        assert_within(&runtime, "status-message", "status-bar");

        runtime.update(|state, _| {
            state.create_format = ArchiveFormat::Vz;
            state.vz_block_size_note = Some("已比较 4 个候选 · 3 块 · 3-bit 算法表 2 B".into());
        });
        runtime.frame(1.2 / 60.0);
        assert_within(&runtime, "build-scroll", "build-settings");
        assert_within(&runtime, "create-confirm", "build-settings");
        assert_within(&runtime, "create-footer-note", "build-settings");
        assert!(runtime.find("vz-auto-size").is_some());
        assert!(runtime.find("create-vz-search-preset").is_some());
        assert!(runtime.find("open-vz-settings").is_some());

        runtime.update(|state, _| {
            state.screen = Screen::Browse;
            state.archive_path = Some(PathBuf::from("D:/Projects/voidzip-demo.zip"));
            state.summary = Some(demo_summary());
        });
        runtime.frame(2.0 / 60.0);
        assert_within(&runtime, "open-archive-top", "top-bar");
        assert_within(&runtime, "new-archive-top", "top-bar");
        assert_within(&runtime, "archive-main", "content-area");
        assert_within(&runtime, "summary-panel", "content-area");
        assert_within(&runtime, "summary-scroll", "summary-panel");
        assert_within(&runtime, "extract-quick", "summary-panel");
        assert_within(&runtime, "extract-choose", "summary-panel");

        runtime.update(|state, _| {
            state.message = Some(Message::error("无法读取压缩包"));
        });
        runtime.frame(3.0 / 60.0);
        runtime.frame(3.1 / 60.0);
        assert_within(&runtime, "error-banner", "shell");
        assert_within(&runtime, "archive-main", "content-area");
        assert_within(&runtime, "summary-panel", "content-area");
        assert_within(&runtime, "summary-scroll", "summary-panel");
        assert_within(&runtime, "extract-quick", "summary-panel");
        assert_within(&runtime, "extract-choose", "summary-panel");

        runtime.update(|state, _| {
            state.archive_path = None;
            state.summary = None;
            state.message = None;
            state.busy = true;
            state.task_label = Some("正在读取压缩包".into());
        });
        for step in 0..10 {
            runtime.frame((4.0 + step as f64 * 0.1) / 60.0);
        }
        assert_within(&runtime, "loading-state", "content-area");

        runtime.update(|state, _| {
            state.busy = false;
            state.task_label = None;
        });
        runtime.frame(5.0 / 60.0);
        assert_within(&runtime, "empty-hero", "content-area");
        assert_within(&runtime, "drop-zone", "content-area");
        assert_within(&runtime, "supported-formats-badge", "drop-zone");
        assert_within(&runtime, "pick-archive-drop", "drop-zone");

        runtime.update(|state, _| {
            state.screen = Screen::Settings;
            state.shell_menu_config = shell_menu::ShellMenuConfig {
                enabled: true,
                ..shell_menu::ShellMenuConfig::default()
            };
        });
        runtime.frame(6.0 / 60.0);
        assert_within(&runtime, "top-bar", "shell");
        assert_within(&runtime, "open-archive-top", "top-bar");
        assert_within(&runtime, "new-archive-top", "top-bar");
        assert_within(&runtime, "settings-main", "content-area");
        assert_within(&runtime, "settings-scroll", "settings-main");
        assert_within(&runtime, "shell-menu-apply", "settings-main");
        assert_within(&runtime, "settings-panel", "content-area");
        assert_within(&runtime, "settings-note", "settings-panel");

        runtime.update(|state, _| state.settings_tab = SettingsTab::Vz);
        runtime.frame(7.0 / 60.0);
        assert_within(&runtime, "settings-tabs", "settings-main");
        assert_within(&runtime, "settings-scroll", "settings-main");
        assert_within(&runtime, "vz-settings-apply", "settings-main");
        assert_within(&runtime, "settings-panel", "content-area");
        assert_within(&runtime, "vz-settings-summary-scroll", "settings-panel");
        assert_within(&runtime, "vz-settings-note", "settings-panel");
    }

    #[test]
    fn vz_settings_tab_toggles_and_saves_options() {
        let mut runtime = runtime();
        runtime.update(|state, _| state.screen = Screen::Settings);
        runtime.frame(1.0 / 60.0);

        let (x, y) = runtime.find("settings-tab-vz").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.settings_tab, SettingsTab::Vz);
        assert_eq!(
            runtime.state.vz_options.search_preset,
            voidzip::archive::VzSearchPreset::Top4
        );

        let (x, y) = runtime.find("vz-search-preset-inc").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(3.0 / 60.0);
        assert_eq!(
            runtime.state.vz_options.search_preset,
            voidzip::archive::VzSearchPreset::Full
        );

        let (x, y) = runtime.find("vz-block-enabled").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(4.0 / 60.0);
        assert!(!runtime.state.vz_options.block_enabled);

        let (x, y) = runtime.find("vz-settings-apply").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(5.0 / 60.0);
        assert_eq!(
            runtime.state.vz_options_saved,
            runtime.state.vz_options.normalized()
        );
    }

    #[test]
    fn create_view_selects_vz_and_shows_auto_block_size() {
        let mut runtime = runtime();
        runtime.update(|state, _| state.screen = Screen::Create);
        runtime.frame(1.0 / 60.0);

        let (x, y) = runtime.find("format-vz").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.create_format, ArchiveFormat::Vz);
        assert!(runtime.find("vz-auto-size").is_some());
        assert!(runtime.find("create-vz-block").is_some());
        assert!(runtime.find("create-vz-search-preset").is_some());
    }

    #[test]
    fn settings_page_edits_the_right_click_menu_configuration() {
        let mut runtime = runtime();
        runtime.update(|state, _| {
            state.screen = Screen::Settings;
            state.shell_menu_config.enabled = true;
            state.shell_menu_saved = state.shell_menu_config;
        });
        runtime.frame(1.0 / 60.0);

        let (x, y) = runtime.find("shell-menu-zip").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert!(!runtime.state.shell_menu_config.compress_zip);

        let (x, y) = runtime.find("shell-menu-enabled").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(3.0 / 60.0);
        assert!(!runtime.state.shell_menu_config.enabled);
    }

    #[test]
    fn auto_compression_is_optional_and_toggleable() {
        let mut runtime = runtime();
        assert!(!runtime.state.auto_compress);
        runtime.update(|state, _| state.screen = Screen::Create);
        runtime.frame(1.0 / 60.0);

        let (x, y) = runtime.find("auto-compress").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert!(runtime.state.auto_compress);
    }

    #[test]
    fn keyboard_focus_activates_navigation() {
        let mut runtime = runtime();
        runtime.update(|_, tx| tx.focus("nav-build", true));
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.presented_focus_key(), Some("nav-build"));

        runtime.key(KeyEvent {
            key: Key::Text(" ".into()),
            mods: rune::Mods::default(),
        });
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.screen, Screen::Create);
    }

    #[test]
    fn loading_and_error_states_are_exposed() {
        let mut runtime = runtime();
        runtime.update(|state, _| {
            state.busy = true;
            state.task_label = Some("正在读取压缩包".into());
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.find("loading-state").is_some());

        runtime.update(|state, _| {
            state.busy = false;
            state.message = Some(Message::error("无法读取压缩包"));
        });
        runtime.frame(2.0 / 60.0);
        assert!(runtime.find("error-banner").is_some());
        assert!(runtime.find("dismiss-error").is_some());

        let (x, y) = runtime.find("dismiss-error").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(3.0 / 60.0);
        assert!(runtime.state.message.is_none());
        assert!(runtime.find("error-banner").is_none());
    }

    #[test]
    fn empty_state_actions_are_discoverable() {
        let runtime = runtime();
        assert!(runtime.find("pick-archive-hero").is_some());
        assert!(runtime.find("create-hero").is_some());
        assert!(runtime.find("pick-archive-drop").is_some());
        assert!(runtime.find("supported-formats-badge").is_some());
    }

    #[test]
    fn top_bar_keeps_one_primary_action_and_hides_noop_new_on_create() {
        let mut runtime = runtime();
        assert!(runtime.find("new-archive-top").is_some());

        let (x, y) = runtime.find("nav-build").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.screen, Screen::Create);
        assert!(runtime.find("new-archive-top").is_none());
        assert!(runtime.find("open-archive-top").is_some());

        let (x, y) = runtime.find("nav-settings").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert_eq!(runtime.state.screen, Screen::Settings);
        assert!(runtime.find("new-archive-top").is_some());
    }

    #[test]
    fn stale_vz_block_size_note_clears_when_inputs_or_settings_change() {
        let mut runtime = runtime();
        runtime.update(|state, _| {
            state.screen = Screen::Create;
            state.create_format = ArchiveFormat::Vz;
            state.create_inputs = vec![PathBuf::from("D:/Projects/voidzip/README.md")];
            state.vz_block_size_note = Some("已比较 4 个候选".into());
        });
        runtime.frame(1.0 / 60.0);
        let (x, y) = runtime.find("remove-input-0").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(2.0 / 60.0);
        assert!(runtime.state.create_inputs.is_empty());
        assert!(runtime.state.vz_block_size_note.is_none());

        runtime.update(|state, _| {
            state.vz_block_size_note = Some("已比较 4 个候选".into());
        });
        let (x, y) = runtime.find("nav-settings").unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(3.0 / 60.0);
        assert_eq!(runtime.state.screen, Screen::Settings);
        assert!(runtime.state.vz_block_size_note.is_none());
    }

    #[test]
    fn duplicate_extraction_directories_are_numbered() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join("demo")).unwrap();
        let target = unique_extraction_dir(temp.path(), Path::new("demo.zip"));
        assert_eq!(target, temp.path().join("demo (2)"));
    }

    #[test]
    fn archive_extension_is_normalized() {
        assert_eq!(
            ensure_extension(PathBuf::from("out.zip"), ArchiveFormat::SevenZ),
            PathBuf::from("out.7z")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("out.7Z"), ArchiveFormat::SevenZ),
            PathBuf::from("out.7Z")
        );
    }

    #[test]
    fn byte_sizes_use_binary_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(percent_text(50, 100), "50%");
    }
}
