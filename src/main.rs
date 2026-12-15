//! VoidZip desktop application.

#![forbid(unsafe_code)]

mod shell_menu;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use rune::tok;
use rune::{
    App, AppSpec, Color, Cursor, Cx, El, FileDialogOptions, Icon, Key, KeyEvent, ScrollSpec,
    TextStyle, Tx, Waker, col, el, icon, oklch, oklcha, row, text,
};
use voidzip::archive::{
    ArchiveFormat, ArchiveSummary, CompressionPolicy, create_archive_with_policy, extract_archive,
    is_supported_archive, open_archive,
};

const WINDOW_SIZE: (f32, f32) = (1180.0, 780.0);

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
const SANS_FAMILIES: &str = "Bahnschrift, Microsoft YaHei UI, Segoe UI";
#[cfg(target_os = "macos")]
const SANS_FAMILIES: &str = "SF Pro Text, PingFang SC";
#[cfg(all(unix, not(target_os = "macos")))]
const SANS_FAMILIES: &str = "Noto Sans, Noto Sans CJK SC";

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
        Self {
            screen: Screen::Browse,
            archive_path: None,
            summary: None,
            create_inputs: Vec::new(),
            create_format: ArchiveFormat::Zip,
            auto_compress: false,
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

    fn start_task(&mut self, task: Task) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.task_label = Some(task.label().to_owned());
        self.spinner_step = 0;
        self.message = None;
        self.last_output = None;

        let sender = self.events_tx.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_task(task)))
                .unwrap_or_else(|_| Err("后台任务异常终止，请重试".into()));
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
            self.message = Some(Message::info(format!("已添加 {added} 个项目")));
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
                self.message = Some(Message::success("压缩包已载入"));
            }
            Ok(TaskOutcome::Created {
                path,
                summary,
                algorithm,
            }) => {
                self.archive_path = Some(path.clone());
                self.summary = Some(summary);
                self.screen = Screen::Browse;
                self.message = Some(Message::success(format!(
                    "已用 {} 创建：{}",
                    algorithm,
                    display_name(&path)
                )));
                self.last_output = Some(path);
            }
            Ok(TaskOutcome::Extracted { path }) => {
                self.message = Some(Message::success(format!("已解压到 {}", path.display())));
                self.last_output = Some(path);
            }
            Err(error) => {
                self.message = Some(Message::error(error));
            }
        }
    }

    fn extract_to(&mut self, parent: PathBuf) {
        let Some(archive) = self.archive_path.clone() else {
            self.message = Some(Message::error("请先打开一个压缩包"));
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
            self.message = Some(Message::error("请先打开一个压缩包"));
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
}

enum Task {
    Open(PathBuf),
    Create {
        format: ArchiveFormat,
        inputs: Vec<PathBuf>,
        destination: PathBuf,
        policy: CompressionPolicy,
    },
    Extract {
        archive: PathBuf,
        destination: PathBuf,
    },
    CreateMinimum {
        inputs: Vec<PathBuf>,
        parent: PathBuf,
        base_name: String,
    },
}

impl Task {
    fn label(&self) -> &'static str {
        match self {
            Self::Open(_) => "正在读取压缩包",
            Self::Create { .. } => "正在创建压缩包",
            Self::Extract { .. } => "正在解压文件",
            Self::CreateMinimum { .. } => "正在比较 ZIP 与 7Z 体积",
        }
    }
}

fn run_task(task: Task) -> Result<TaskOutcome, String> {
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
        } => create_minimum_archive(&inputs, &parent, &base_name),
    }
}

fn create_minimum_archive(
    inputs: &[PathBuf],
    parent: &Path,
    base_name: &str,
) -> Result<TaskOutcome, String> {
    let temp_dir = tempfile::Builder::new()
        .prefix(".voidzip-min-")
        .tempdir_in(parent)
        .map_err(|error| error.to_string())?;
    let zip_path = temp_dir.path().join("candidate.zip");
    let sevenz_path = temp_dir.path().join("candidate.7z");
    let zip_result = create_archive_with_policy(
        ArchiveFormat::Zip,
        inputs,
        &zip_path,
        CompressionPolicy::AutoBest,
    );
    let sevenz_result = create_archive_with_policy(
        ArchiveFormat::SevenZ,
        inputs,
        &sevenz_path,
        CompressionPolicy::AutoBest,
    );

    let mut candidates: Vec<(ArchiveFormat, &Path, String, u64)> = Vec::new();
    if let Ok(report) = zip_result
        && let Ok(metadata) = zip_path.metadata()
    {
        candidates.push((
            ArchiveFormat::Zip,
            &zip_path,
            report.algorithm,
            metadata.len(),
        ));
    }
    if let Ok(report) = sevenz_result
        && let Ok(metadata) = sevenz_path.metadata()
    {
        candidates.push((
            ArchiveFormat::SevenZ,
            &sevenz_path,
            report.algorithm,
            metadata.len(),
        ));
    }

    let (format, source, algorithm, _) = candidates
        .into_iter()
        .min_by_key(|(_, _, _, size)| *size)
        .ok_or_else(|| "ZIP 与 7Z 均无法完成压缩".to_owned())?;
    let destination = unique_archive_path(parent, base_name, format);
    std::fs::copy(source, &destination).map_err(|error| error.to_string())?;
    let summary = open_archive(&destination).map_err(|error| error.to_string())?;
    Ok(TaskOutcome::Created {
        path: destination,
        summary,
        algorithm: format!("{} · {}", format.label(), algorithm),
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

fn pick_archive(_state: &mut AppState, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "打开压缩包".into(),
        confirm_label: Some("打开".into()),
        ..Default::default()
    }
    .filter("压缩包", &["zip", "7z", "rar"]);
    tx.open_file(options, |state: &mut AppState, result, _| match result {
        Ok(Some(path)) => state.open_path(path),
        Ok(None) => {}
        Err(error) => state.message = Some(Message::error(format!("无法打开文件选择器：{error}"))),
    });
}

fn pick_create_files(_state: &mut AppState, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "添加文件".into(),
        confirm_label: Some("添加".into()),
        ..Default::default()
    };
    tx.open_files(options, |state: &mut AppState, result, _| match result {
        Ok(Some(paths)) => state.add_inputs(paths),
        Ok(None) => {}
        Err(error) => state.message = Some(Message::error(format!("无法选择文件：{error}"))),
    });
}

fn pick_create_folder(_state: &mut AppState, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "添加文件夹".into(),
        confirm_label: Some("添加".into()),
        ..Default::default()
    };
    tx.open_folder(options, |state: &mut AppState, result, _| match result {
        Ok(Some(path)) => state.add_inputs([path]),
        Ok(None) => {}
        Err(error) => state.message = Some(Message::error(format!("无法选择文件夹：{error}"))),
    });
}

fn pick_extract_folder(_state: &mut AppState, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "选择解压位置".into(),
        confirm_label: Some("选择".into()),
        ..Default::default()
    };
    tx.open_folder(options, |state: &mut AppState, result, _| match result {
        Ok(Some(path)) => state.extract_to(path),
        Ok(None) => {}
        Err(error) => state.message = Some(Message::error(format!("无法选择文件夹：{error}"))),
    });
}

fn save_new_archive(state: &mut AppState, tx: &mut Tx) {
    if state.create_inputs.is_empty() || state.busy {
        return;
    }
    let format = state.create_format;
    if !format.can_create() {
        state.message = Some(Message::error("该格式当前仅支持读取"));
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
        title: "保存压缩包".into(),
        file_name: Some(file_name),
        confirm_label: Some("创建".into()),
        name_field_label: Some("文件名：".into()),
        ..Default::default()
    }
    .filter(format.label(), &[format.extension()]);
    let inputs = state.create_inputs.clone();
    let policy = if state.auto_compress {
        CompressionPolicy::AutoBest
    } else {
        CompressionPolicy::Standard
    };

    tx.save_file(
        options,
        move |state: &mut AppState, result, _| match result {
            Ok(Some(path)) => {
                let destination = ensure_extension(path, format);
                state.start_task(Task::Create {
                    format,
                    inputs: inputs.clone(),
                    destination,
                    policy,
                });
            }
            Ok(None) => {}
            Err(error) => {
                state.message = Some(Message::error(format!("无法打开保存对话框：{error}")))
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
            text_muted: oklch(0.60, 0.007, 255.0),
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
            text_muted: oklch(0.52, 0.009, 255.0),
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
        .on_press(move |state: &mut AppState, _tx: &mut Tx| state.screen = target)
}

fn top_bar(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    row()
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
                .child(small_text("本地压缩工具", 9.8, 500.0, p.text_muted)),
        )
        .child(el().w(1.0).h(25.0).fill(p.line_strong))
        .child(nav_tab(state, dark, "nav-archive", "浏览", Screen::Browse))
        .child(nav_tab(state, dark, "nav-build", "打包", Screen::Create))
        .child(nav_tab(
            state,
            dark,
            "nav-settings",
            "设置",
            Screen::Settings,
        ))
        .child(el().grow(1.0))
        .child(quiet_button(
            "open-archive-top",
            "打开压缩包",
            dark,
            state.busy,
            |state: &mut AppState, tx: &mut Tx| pick_archive(state, tx),
        ))
        .child(primary_button(
            "new-archive-top",
            "新建压缩包",
            dark,
            state.busy,
            |state: &mut AppState, _tx: &mut Tx| {
                state.screen = Screen::Create;
            },
        ))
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
        .w(392.0)
        .h_full()
        .min_h(0.0)
        .padding(22.0)
        .gap(14.0)
        .fill(p.panel)
        .corners([16.0, 5.0, 16.0, 5.0])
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
        .child(small_text("正在读取压缩包…", 10.8, 450.0, p.text_muted));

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
        .child(display_text("文件归档，\n不必绕路。", 46.0, p.text))
        .child(
            text("打开 ZIP、7Z 或 RAR 查看内容，或者选择文件直接打包。所有操作都在本机完成。")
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
                    "打开压缩包",
                    dark,
                    false,
                    |state: &mut AppState, tx: &mut Tx| pick_archive(state, tx),
                ))
                .child(secondary_button(
                    "create-hero",
                    "新建压缩包",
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
                .child(meta_block("本地处理", "不上传文件", dark))
                .child(meta_block("拖放优先", "直接拖入窗口", dark))
                .child(meta_block("安全解压", "路径穿越校验", dark)),
        );

    let drop_zone = col()
        .key("drop-zone")
        .role("group")
        .label("压缩包拖放区域")
        .w(392.0)
        .h_full()
        .min_h(420.0)
        .padding(22.0)
        .gap(14.0)
        .fill(if drop_active {
            p.accent.alpha(0.09)
        } else {
            p.panel
        })
        .corners([16.0, 5.0, 16.0, 5.0])
        .border(
            if drop_active { 1.5 } else { 1.0 },
            if drop_active { p.accent } else { p.line_strong },
        )
        .child(
            row()
                .w_full()
                .items_center()
                .child(el().grow(1.0))
                .child(badge("ZIP / 7Z / RAR", p.accent, dark)),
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
                .child(heading_text("拖入压缩包", 25.0, p.text))
                .child(small_text(
                    "也可以点击按钮选择文件",
                    11.5,
                    420.0,
                    p.text_soft,
                ))
                .child(small_text(
                    "浏览内容或解压到独立目录",
                    11.5,
                    420.0,
                    p.text_soft,
                ))
                .child(primary_button(
                    "pick-archive-drop",
                    "选择压缩包",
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
                .child(micro_text("不上传", p.text_muted)),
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
        .child(micro_text(label, p.text_muted))
        .child(el().grow(1.0))
        .child(mono_text(
            value,
            11.5,
            if emphasis { 680.0 } else { 520.0 },
            if emphasis { p.accent } else { p.text },
        ))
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
            .scroll_edge_fade(12.0)
            .child(info_line(
                "文件",
                summary.file_count.to_string(),
                dark,
                false,
            ))
            .child(info_line(
                "原始大小",
                format_bytes(summary.total_size),
                dark,
                false,
            ))
            .child(info_line(
                "磁盘大小",
                format_bytes(summary.archive_size),
                dark,
                false,
            ))
            .child(info_line(
                "压缩数据",
                summary
                    .compressed_size
                    .map(format_bytes)
                    .unwrap_or_else(|| "未公开".into()),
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
                            .child(micro_text("压缩率", p.text_muted))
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
        details = details.child(micro_text("RAR 只读", p.text_muted));
    }

    col()
        .key("summary-panel")
        .w(282.0)
        .h_full()
        .min_h(0.0)
        .padding(18.0)
        .gap(13.0)
        .fill(p.panel)
        .corners([16.0, 5.0, 16.0, 5.0])
        .border(1.0, p.line)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(10.0)
                .child(mono_text(summary.format.label(), 42.0, 800.0, p.accent).grow(1.0))
                .child(badge(
                    format!("{} 项", summary.entry_count),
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
        .child(
            primary_button(
                "extract-quick",
                "快速解压",
                dark,
                state.busy,
                |state: &mut AppState, _tx: &mut Tx| state.extract_beside_archive(),
            )
            .w_full(),
        )
        .child(
            secondary_button(
                "extract-choose",
                "选择解压位置",
                dark,
                state.busy,
                |state: &mut AppState, tx: &mut Tx| pick_extract_folder(state, tx),
            )
            .w_full(),
        )
        .child(micro_text("同名目录自动编号，不覆盖已有内容", p.text_muted))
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
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(16.0);
    if summary.entries.is_empty() {
        list = list.child(col().w_full().h(190.0).center().child(small_text(
            "这个压缩包没有条目",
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
                .child(column_header("路径", None, dark, true))
                .child(column_header("原始", Some(92.0), dark, false))
                .child(column_header("压缩后", Some(92.0), dark, false))
                .child(column_header("占比", Some(55.0), dark, false))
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
    let kind = if path.is_dir() { "文件夹" } else { "文件" };
    row()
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
                .label(format!("移除 {}", path.display()))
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
                    }
                }),
        )
}

fn format_choice<F>(
    key: &'static str,
    label: &'static str,
    detail: &'static str,
    selected: bool,
    dark: bool,
    on_press: F,
) -> El
where
    F: Fn(&mut AppState, &mut Tx) + 'static,
{
    let p = palette(dark);
    col()
        .key(key)
        .role("radio")
        .label(label)
        .checked(selected)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .w_full()
        .padding(11.0)
        .gap(3.0)
        .corners([9.0, 3.0, 9.0, 3.0])
        .fill(if selected {
            p.accent.alpha(0.1)
        } else {
            Color::TRANSPARENT
        })
        .hover(p.text.alpha(0.035))
        .press(p.text.alpha(0.07))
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
        .child(
            row()
                .w_full()
                .items_center()
                .child(
                    mono_text(label, 18.0, 760.0, if selected { p.accent } else { p.text })
                        .grow(1.0),
                )
                .child(if selected {
                    micro_text("已选择", p.accent)
                } else {
                    el().w(0.0)
                }),
        )
        .child(small_text(detail, 10.2, 420.0, p.text_muted))
        .on_press(on_press)
}

fn auto_compress_toggle(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let selected = state.auto_compress;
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
        .label("自动选择最高压缩率")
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
                        "自动选择最高压缩率",
                        11.2,
                        600.0,
                        if selected { p.accent } else { p.text },
                    )
                    .max_lines(1)
                    .elide_middle(),
                )
                .child(
                    small_text(
                        "逐个试压选最小体积；较慢，ZIP 可能降低兼容性",
                        9.6,
                        420.0,
                        p.text_muted,
                    )
                    .max_lines(2),
                ),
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
    let sevenz_selected = state.create_format == ArchiveFormat::SevenZ;

    let mut input_list = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(14.0);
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
                .child(heading_text("还没有待压缩项目", 16.0, p.text))
                .child(small_text(
                    "添加文件或文件夹后即可创建压缩包",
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

    let left = col()
        .key("build-main")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .gap(13.0)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(10.0)
                .child(col().grow(1.0).gap(4.0).child(display_text(
                    "选择要打包的内容",
                    31.0,
                    p.text,
                )))
                .child(secondary_button(
                    "add-files",
                    "添加文件",
                    dark,
                    state.busy,
                    |state: &mut AppState, tx: &mut Tx| pick_create_files(state, tx),
                ))
                .child(secondary_button(
                    "add-folder",
                    "添加文件夹",
                    dark,
                    state.busy,
                    |state: &mut AppState, tx: &mut Tx| pick_create_folder(state, tx),
                ))
                .child(if !state.create_inputs.is_empty() {
                    quiet_button(
                        "clear-inputs",
                        "清空",
                        dark,
                        state.busy,
                        |state: &mut AppState, _tx: &mut Tx| {
                            state.create_inputs.clear();
                            state.message = Some(Message::info("已清空待压缩项目"));
                        },
                    )
                } else {
                    el().w(0.0)
                }),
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

    let settings_scroll = col()
        .key("build-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(9.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(12.0)
        .child(format_choice(
            "format-zip",
            "ZIP",
            "Deflate · 兼容性优先",
            zip_selected,
            dark,
            |state: &mut AppState, _tx: &mut Tx| state.create_format = ArchiveFormat::Zip,
        ))
        .child(format_choice(
            "format-7z",
            "7Z",
            "LZMA2 · 更高压缩率",
            sevenz_selected,
            dark,
            |state: &mut AppState, _tx: &mut Tx| state.create_format = ArchiveFormat::SevenZ,
        ))
        .child(auto_compress_toggle(state, dark))
        .child(divider(dark))
        .child(info_line(
            "压缩",
            if state.auto_compress {
                "自动试压".into()
            } else if zip_selected {
                "DEFLATE".into()
            } else {
                "LZMA2".into()
            },
            dark,
            state.auto_compress,
        ))
        .child(info_line(
            "扩展名",
            format!(".{}", state.create_format.extension()),
            dark,
            true,
        ));

    let right = col()
        .key("build-settings")
        .w(286.0)
        .h_full()
        .min_h(0.0)
        .padding(18.0)
        .gap(13.0)
        .fill(p.panel_alt)
        .corners([20.0, 7.0, 20.0, 7.0])
        .border(1.0, p.line)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(heading_text("打包设置", 23.0, p.text).grow(1.0))
                .child(badge(
                    format!("{} 项", state.create_inputs.len()),
                    p.text_soft,
                    dark,
                )),
        )
        .child(small_text(
            "选择格式和压缩策略，然后保存到本地。",
            10.6,
            420.0,
            p.text_soft,
        ))
        .child(settings_scroll)
        .child(
            primary_button(
                "create-confirm",
                "创建压缩包",
                dark,
                !can_create,
                |state: &mut AppState, tx: &mut Tx| save_new_archive(state, tx),
            )
            .w_full(),
        )
        .child(micro_text("后台执行，不阻塞界面", p.text_muted).key("create-footer-note"));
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
                .child(small_text(title, 11.6, 620.0, p.text))
                .child(small_text(detail, 9.8, 420.0, p.text_muted)),
        )
        .child(switch_visual(format!("{key}-switch"), selected, dark))
        .on_press(on_press)
}

fn apply_shell_menu_settings(state: &mut AppState, tx: &mut Tx) {
    if !shell_menu::supported() {
        state.message = Some(Message::error("当前系统不支持 Windows 右键菜单"));
        return;
    }
    let config = state.shell_menu_config;
    match shell_menu::apply_current_user(config) {
        Ok(()) => {
            state.shell_menu_saved = config;
            state.message = Some(Message::success(if config.enabled {
                "右键菜单配置已应用；资源管理器会读取新配置"
            } else {
                "右键菜单已关闭并移除"
            }));
        }
        Err(error) => state.message = Some(Message::error(error)),
    }
    let _ = tx;
}

fn settings_view(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let config = state.shell_menu_config;
    let dirty = config != state.shell_menu_saved;
    let invalid = config.enabled && !config.has_commands();
    let visible_command_count = if config.enabled {
        config.command_count()
    } else {
        0
    };
    let (status, status_color) = if dirty {
        ("待应用", p.accent)
    } else if state.shell_menu_saved.enabled {
        ("已启用", p.success)
    } else {
        ("未启用", p.text_soft)
    };

    let scroll = col()
        .key("settings-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(9.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(12.0)
        .child(setting_row(
            SettingSpec {
                key: "shell-menu-enabled",
                role: "switch",
                title: "启用 VoidZip 右键菜单",
                detail: "在 Windows 10/11 文件与文件夹右键菜单中显示 VoidZip 子菜单",
                selected: config.enabled,
                enabled: true,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell_menu_config.enabled = !state.shell_menu_config.enabled;
            },
        ))
        .child(small_text("子菜单命令", 10.2, 620.0, p.text_muted))
        .child(setting_row(
            SettingSpec {
                key: "shell-menu-open-ui",
                role: "checkbox",
                title: "打开压缩界面",
                detail: "打开 VoidZip 打包页并预填所选内容",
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
                title: "压缩为 ZIP",
                detail: "直接在所选位置创建标准 ZIP 压缩包",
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
                title: "压缩为 7Z",
                detail: "直接在所选位置创建标准 7Z 压缩包",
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
                title: "压缩为最小",
                detail: "分别评估 ZIP 与 7Z 自动择优结果，保留更小的文件",
                selected: config.compress_minimum,
                enabled: config.enabled,
            },
            dark,
            |state: &mut AppState, _tx: &mut Tx| {
                state.shell_menu_config.compress_minimum =
                    !state.shell_menu_config.compress_minimum;
            },
        ));

    let left = col()
        .key("settings-main")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .gap(13.0)
        .child(display_text("设置", 31.0, p.text))
        .child(small_text(
            "管理 Windows 资源管理器右键菜单。配置只写入当前用户，不需要管理员权限。",
            10.8,
            420.0,
            p.text_soft,
        ))
        .child(scroll)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(10.0)
                .child(
                    text(if invalid {
                        "至少需要启用一个子菜单命令"
                    } else if dirty {
                        "当前修改尚未应用"
                    } else if !shell_menu::supported() {
                        "当前系统不支持右键菜单集成"
                    } else if state.shell_menu_saved.enabled {
                        "资源管理器会读取当前配置"
                    } else {
                        "右键菜单当前处于关闭状态"
                    })
                    .font(TextStyle::new(10.4, 480.0))
                    .color(if invalid { p.danger } else { p.text_muted })
                    .grow(1.0)
                    .max_lines(1)
                    .elide_middle(),
                )
                .child(secondary_button(
                    "shell-menu-open-folder",
                    "打开应用目录",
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
                    "应用配置",
                    dark,
                    invalid || !shell_menu::supported(),
                    |state: &mut AppState, tx: &mut Tx| apply_shell_menu_settings(state, tx),
                )),
        );

    let right = col()
        .key("settings-panel")
        .w(282.0)
        .h_full()
        .min_h(0.0)
        .padding(18.0)
        .gap(13.0)
        .fill(p.panel_alt)
        .corners([16.0, 5.0, 16.0, 5.0])
        .border(1.0, p.line)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(heading_text("集成状态", 23.0, p.text).grow(1.0))
                .child(badge(status, status_color, dark)),
        )
        .child(divider(dark))
        .child(info_line("支持系统", "Windows 10 / 11".into(), dark, false))
        .child(info_line("作用范围", "当前用户".into(), dark, false))
        .child(info_line("注册位置", "HKCU".into(), dark, false))
        .child(info_line(
            "可见命令",
            format!("{} / 4", visible_command_count),
            dark,
            visible_command_count > 0,
        ))
        .child(el().grow(1.0))
        .child(
            small_text(
                "修改后点击“应用配置”才会写入注册表。关闭总开关会移除 VoidZip 菜单。",
                9.8,
                420.0,
                p.text_muted,
            )
            .key("settings-note")
            .w_full()
            .max_lines(4),
        );

    row()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(22.0)
        .child(left)
        .child(right)
}

fn status_bar(state: &AppState, dark: bool) -> El {
    let p = palette(dark);
    let (message, color) = if let Some(message) = &state.message {
        match message.tone {
            MessageTone::Info => (message.text.clone(), p.text_muted),
            MessageTone::Success => (message.text.clone(), p.success),
            MessageTone::Error => ("操作未完成".into(), p.danger),
        }
    } else if state.busy {
        let dots = ".".repeat((state.spinner_step % 4) as usize);
        (
            format!(
                "{}{}",
                state.task_label.as_deref().unwrap_or("处理中"),
                dots
            ),
            p.accent,
        )
    } else {
        ("就绪".into(), p.text_muted)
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
                .font(TextStyle::new(10.4, 440.0))
                .color(color)
                .max_lines(1)
                .elide_middle(),
        );
    if state.last_output.is_some() {
        left = left.child(
            el().key("reveal-output")
                .role("button")
                .label("显示输出位置")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .px(6.0)
                .py(2.0)
                .radius(3.0)
                .hover(p.text.alpha(0.04))
                .focus_ring(1.0, 2.0, p.accent.alpha(0.55))
                .child(micro_text("显示位置", p.accent))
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
        .child(micro_text("本地处理 / ZIP / 7Z / RAR", p.text_muted))
}

fn view(state: &AppState, cx: &mut Cx<AppState>) -> El {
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
        .corners([16.0, 5.0, 16.0, 5.0])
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
                state.message = Some(Message::success("压缩包已载入"));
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
                state.task_label = Some("正在解压文件".into());
                state.spinner_step = 2;
            }),
            ("loading", |state| {
                state.busy = true;
                state.task_label = Some("正在读取压缩包".into());
                state.spinner_step = 2;
            }),
            ("error", |state| {
                state.archive_path = Some(PathBuf::from("D:/Projects/broken-archive.zip"));
                state.summary = Some(demo_summary());
                state.message = Some(Message::error(
                    "无法读取压缩包：文件已损坏或扩展名与内容不匹配",
                ));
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
        state.message = Some(Message::error("右键菜单没有传入选中的文件或文件夹"));
        return Some(state);
    }

    match action {
        ShellAction::OpenInterface => {
            state.message = Some(Message::info(format!(
                "已从右键菜单添加 {} 个项目",
                state.create_inputs.len()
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
    rune::set_app_id("dev.voidzip.app");
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();

    #[cfg(windows)]
    {
        if args
            .iter()
            .any(|arg| arg.to_string_lossy() == "--install-shell-menu")
        {
            match shell_menu::install_current_user() {
                Ok(()) => println!("VoidZip 右键菜单已启用。"),
                Err(error) => {
                    eprintln!("启用右键菜单失败：{error}");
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
                Ok(()) => println!("VoidZip 右键菜单已移除。"),
                Err(error) => {
                    eprintln!("移除右键菜单失败：{error}");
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
        let outcome = create_minimum_archive(&[file], temp.path(), "report").unwrap();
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
            ArchiveFormat::Zip | ArchiveFormat::SevenZ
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
        assert_within(&runtime, "content-area", "shell");
        assert_within(&runtime, "status-bar", "shell");
        assert_within(&runtime, "build-main", "content-area");
        assert_within(&runtime, "build-settings", "content-area");
        assert_within(&runtime, "build-scroll", "build-settings");
        assert_within(&runtime, "auto-compress", "build-scroll");
        assert_within(&runtime, "auto-compress-switch", "auto-compress");
        assert_within(&runtime, "create-confirm", "build-settings");
        assert_within(&runtime, "create-footer-note", "build-settings");

        runtime.update(|state, _| {
            state.screen = Screen::Browse;
            state.archive_path = Some(PathBuf::from("D:/Projects/voidzip-demo.zip"));
            state.summary = Some(demo_summary());
        });
        runtime.frame(2.0 / 60.0);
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

        runtime.update(|state, _| {
            state.screen = Screen::Settings;
            state.shell_menu_config = shell_menu::ShellMenuConfig {
                enabled: true,
                ..shell_menu::ShellMenuConfig::default()
            };
        });
        runtime.frame(6.0 / 60.0);
        assert_within(&runtime, "top-bar", "shell");
        assert_within(&runtime, "settings-main", "content-area");
        assert_within(&runtime, "settings-scroll", "settings-main");
        assert_within(&runtime, "shell-menu-apply", "settings-main");
        assert_within(&runtime, "settings-panel", "content-area");
        assert_within(&runtime, "settings-note", "settings-panel");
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
    }

    #[test]
    fn empty_state_actions_are_discoverable() {
        let runtime = runtime();
        assert!(runtime.find("pick-archive-hero").is_some());
        assert!(runtime.find("create-hero").is_some());
        assert!(runtime.find("pick-archive-drop").is_some());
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
