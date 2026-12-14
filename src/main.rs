//! VoidZip desktop application.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use rune::tok::{self, radius};
use rune::{
    App, AppSpec, Color, Cursor, Cx, El, FileDialogOptions, Key, KeyEvent, ScrollSpec, TextStyle,
    Tx, Waker, col, el, row, text,
};
use voidzip::archive::{
    ArchiveFormat, ArchiveSummary, create_archive, extract_archive, is_supported_archive,
    open_archive,
};

const WINDOW_SIZE: (f32, f32) = (1120.0, 760.0);
const ACCENT_INDEX: usize = 0;

#[cfg(target_os = "windows")]
const SANS_FAMILIES: &str = "Segoe UI Variable, Microsoft YaHei UI, Segoe UI";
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
    busy: bool,
    task_label: Option<String>,
    spinner_step: u64,
    message: Option<Message>,
    last_output: Option<PathBuf>,
    drop_active: bool,
    events_tx: Sender<TaskEvent>,
    events_rx: Receiver<TaskEvent>,
    waker: Option<Waker>,
}

impl AppState {
    fn new() -> Self {
        let (events_tx, events_rx) = mpsc::channel();
        Self {
            screen: Screen::Browse,
            archive_path: None,
            summary: None,
            create_inputs: Vec::new(),
            create_format: ArchiveFormat::Zip,
            busy: false,
            task_label: None,
            spinner_step: 0,
            message: None,
            last_output: None,
            drop_active: false,
            events_tx,
            events_rx,
            waker: None,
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
            Ok(TaskOutcome::Created { path, summary }) => {
                self.archive_path = Some(path.clone());
                self.summary = Some(summary);
                self.screen = Screen::Browse;
                self.message = Some(Message::success(format!(
                    "压缩包已创建：{}",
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
    },
    Extract {
        archive: PathBuf,
        destination: PathBuf,
    },
}

impl Task {
    fn label(&self) -> &'static str {
        match self {
            Self::Open(_) => "正在读取压缩包",
            Self::Create { .. } => "正在创建压缩包",
            Self::Extract { .. } => "正在解压文件",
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
        } => {
            create_archive(format, &inputs, &destination).map_err(|error| error.to_string())?;
            let summary = open_archive(&destination).map_err(|error| error.to_string())?;
            Ok(TaskOutcome::Created {
                path: destination,
                summary,
            })
        }
        Task::Extract {
            archive,
            destination,
        } => {
            extract_archive(&archive, &destination).map_err(|error| error.to_string())?;
            Ok(TaskOutcome::Extracted { path: destination })
        }
    }
}

fn setup(state: &mut AppState, waker: Waker) {
    state.waker = Some(waker);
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

    tx.save_file(
        options,
        move |state: &mut AppState, result, _| match result {
            Ok(Some(path)) => {
                let destination = ensure_extension(path, format);
                state.start_task(Task::Create {
                    format,
                    inputs: inputs.clone(),
                    destination,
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

fn badge(label: impl Into<String>, color: Color, dark: bool) -> El {
    let _ = dark;
    row()
        .items_center()
        .justify_center()
        .h(22.0)
        .px(8.0)
        .radius(radius::SM)
        .fill(color.alpha(0.14))
        .border(1.0, color.alpha(0.32))
        .child(small_text(label, 10.5, 700.0, color))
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
    let key = key.into();
    let label = label.into();
    let accent = tok::accent(ACCENT_INDEX, dark);
    el().key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .px(14.0)
        .h(34.0)
        .radius(radius::MD)
        .fill(if disabled { accent.alpha(0.38) } else { accent })
        .hover(accent.alpha(0.88))
        .press(accent.alpha(0.76))
        .border(1.0, accent.alpha(0.5))
        .disabled(disabled)
        .child(
            text(label)
                .font(TextStyle::new(12.0, 650.0))
                .color(Color::WHITE),
        )
        .on_press(on_press)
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
    let key = key.into();
    let label = label.into();
    let t = tok::theme(dark);
    el().key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .px(13.0)
        .h(34.0)
        .radius(radius::MD)
        .fill(t.card)
        .hover(t.hover)
        .press(t.press)
        .border(1.0, t.card_border)
        .disabled(disabled)
        .child(text(label).font(TextStyle::new(12.0, 550.0)).color(t.text))
        .on_press(on_press)
}

fn logo(dark: bool) -> El {
    let accent = tok::accent(ACCENT_INDEX, dark);
    el().size(36.0, 36.0)
        .radius(11.0)
        .linear_gradient(135.0, [(0.0, accent), (1.0, accent.alpha(0.62))])
        .center()
        .child(
            text("VZ")
                .font(TextStyle::new(13.0, 800.0))
                .color(Color::WHITE),
        )
}

fn nav_item(
    state: &AppState,
    dark: bool,
    key: &'static str,
    label: &'static str,
    subtitle: &'static str,
    target: Screen,
) -> El {
    let t = tok::theme(dark);
    let accent = tok::accent(ACCENT_INDEX, dark);
    let active = state.screen == target;
    col()
        .key(key)
        .w_full()
        .padding(10.0)
        .gap(2.0)
        .radius(radius::MD)
        .fill(if active {
            accent.alpha(0.14)
        } else {
            Color::TRANSPARENT
        })
        .hover(t.hover)
        .press(t.press)
        .border(
            1.0,
            if active {
                accent.alpha(0.24)
            } else {
                Color::TRANSPARENT
            },
        )
        .cursor(Cursor::Pointer)
        .focusable(true)
        .role("button")
        .label(label)
        .child(small_text(
            label,
            12.5,
            600.0,
            if active { accent } else { t.text },
        ))
        .child(small_text(subtitle, 10.5, 400.0, t.text_secondary))
        .on_press(move |state: &mut AppState, _tx: &mut Tx| state.screen = target)
}

fn sidebar(state: &AppState, dark: bool) -> El {
    let t = tok::theme(dark);
    let accent = tok::accent(ACCENT_INDEX, dark);
    col()
        .w(212.0)
        .h_full()
        .padding(14.0)
        .gap(8.0)
        .radius(14.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .px(2.0)
                .pb(8.0)
                .child(small_text("工作区", 10.5, 700.0, t.text_secondary))
                .child(el().grow(1.0))
                .child(badge("LOCAL", accent, dark)),
        )
        .child(nav_item(
            state,
            dark,
            "nav-browse",
            "浏览压缩包",
            "查看并解压归档",
            Screen::Browse,
        ))
        .child(nav_item(
            state,
            dark,
            "nav-create",
            "新建压缩包",
            "创建 ZIP 或 7Z",
            Screen::Create,
        ))
        .child(el().w_full().h(1.0).my(7.0).fill(t.separator))
        .child(small_text("格式支持", 10.5, 700.0, t.text_secondary))
        .child(support_row("ZIP", "读写", true, dark))
        .child(support_row("7Z", "读写", true, dark))
        .child(support_row("RAR", "只读", true, dark))
        .child(support_row("VZ", "规划中", false, dark))
        .child(el().grow(1.0))
        .child(
            col()
                .gap(4.0)
                .padding(10.0)
                .radius(radius::MD)
                .fill(t.bg.alpha(0.42))
                .border(1.0, t.separator)
                .child(small_text("完全本地处理", 11.0, 650.0, t.text))
                .child(small_text(
                    "文件不会上传到任何服务器",
                    10.0,
                    400.0,
                    t.text_secondary,
                )),
        )
}
fn support_row(name: &'static str, access: &'static str, available: bool, dark: bool) -> El {
    let t = tok::theme(dark);
    let accent = tok::accent(ACCENT_INDEX, dark);
    row()
        .w_full()
        .items_center()
        .gap(8.0)
        .padding(7.0)
        .radius(radius::SM)
        .child(small_text(
            name,
            11.5,
            700.0,
            if available { t.text } else { t.text_secondary },
        ))
        .child(el().grow(1.0))
        .child(if available {
            small_text(access, 10.0, 500.0, accent)
        } else {
            small_text(access, 10.0, 500.0, t.text_secondary)
        })
}
fn top_bar(state: &AppState, dark: bool) -> El {
    let t = tok::theme(dark);
    row()
        .w_full()
        .h(56.0)
        .items_center()
        .gap(10.0)
        .child(logo(dark))
        .child(
            col()
                .gap(0.0)
                .child(
                    text("VoidZip")
                        .font(TextStyle::new(17.0, 750.0))
                        .color(t.text),
                )
                .child(small_text(
                    "原生 Rust 压缩工作台",
                    10.5,
                    400.0,
                    t.text_secondary,
                )),
        )
        .child(el().grow(1.0))
        .child(secondary_button(
            "open-archive",
            "打开压缩包",
            dark,
            state.busy,
            |state: &mut AppState, tx: &mut Tx| pick_archive(state, tx),
        ))
        .child(primary_button(
            "new-archive",
            "新建压缩包",
            dark,
            state.busy,
            |state: &mut AppState, _tx: &mut Tx| {
                state.screen = Screen::Create;
            },
        ))
}
fn empty_browse(dark: bool, drop_active: bool) -> El {
    let t = tok::theme(dark);
    let accent = tok::accent(ACCENT_INDEX, dark);
    col()
        .w_full()
        .h_full()
        .center()
        .gap(12.0)
        .padding(28.0)
        .radius(14.0)
        .fill(if drop_active {
            accent.alpha(0.12)
        } else {
            t.bg.alpha(0.24)
        })
        .border(1.5, if drop_active { accent } else { t.separator })
        .child(
            el().size(64.0, 64.0)
                .radius(18.0)
                .linear_gradient(145.0, [(0.0, accent.alpha(0.9)), (1.0, accent.alpha(0.45))])
                .center()
                .child(
                    text("ZIP")
                        .font(TextStyle::new(15.0, 800.0))
                        .color(Color::WHITE),
                ),
        )
        .child(
            text("拖入压缩包")
                .font(TextStyle::new(24.0, 720.0))
                .color(t.text),
        )
        .child(small_text(
            "支持 ZIP、7Z、RAR，也可以点击下方按钮选择文件",
            12.0,
            400.0,
            t.text_secondary,
        ))
        .child(primary_button(
            "pick-archive-empty",
            "选择压缩包",
            dark,
            false,
            |state: &mut AppState, tx: &mut Tx| pick_archive(state, tx),
        ))
        .child(small_text(
            "Ctrl/⌘ + O 打开 · Ctrl/⌘ + N 新建",
            10.5,
            400.0,
            t.text_secondary,
        ))
}
fn stat_card(title: &'static str, value: String, detail: String, accent: bool, dark: bool) -> El {
    let t = tok::theme(dark);
    let accent_color = tok::accent(ACCENT_INDEX, dark);
    col()
        .grow(1.0)
        .gap(3.0)
        .padding(12.0)
        .radius(radius::MD)
        .fill(if accent {
            accent_color.alpha(0.10)
        } else {
            t.bg.alpha(0.32)
        })
        .border(
            1.0,
            if accent {
                accent_color.alpha(0.25)
            } else {
                t.separator
            },
        )
        .child(small_text(title, 10.0, 650.0, t.text_secondary))
        .child(small_text(
            value,
            18.0,
            720.0,
            if accent { accent_color } else { t.text },
        ))
        .child(small_text(detail, 10.0, 400.0, t.text_secondary))
}
fn archive_header(state: &AppState, summary: &ArchiveSummary, dark: bool) -> El {
    let t = tok::theme(dark);
    let accent = tok::accent(ACCENT_INDEX, dark);
    let path = state
        .archive_path
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    col()
        .w_full()
        .gap(12.0)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(10.0)
                .child(
                    text(summary.file_name.clone())
                        .font(TextStyle::new(22.0, 720.0))
                        .color(t.text)
                        .grow(1.0)
                        .max_lines(1)
                        .elide_middle(),
                )
                .child(badge(summary.format.label(), accent, dark))
                .child(secondary_button(
                    "choose-extract",
                    "解压到…",
                    dark,
                    state.busy,
                    |state: &mut AppState, tx: &mut Tx| pick_extract_folder(state, tx),
                ))
                .child(primary_button(
                    "extract-beside",
                    "快速解压",
                    dark,
                    state.busy,
                    |state: &mut AppState, _tx: &mut Tx| state.extract_beside_archive(),
                )),
        )
        .child(
            text(path)
                .font(TextStyle::new(10.5, 400.0))
                .color(t.text_secondary)
                .w_full()
                .max_lines(1)
                .elide_middle(),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(stat_card(
                    "条目",
                    summary.entry_count.to_string(),
                    format!("{} 个文件", summary.file_count),
                    false,
                    dark,
                ))
                .child(stat_card(
                    "原始大小",
                    format_bytes(summary.total_size),
                    "解压后".into(),
                    false,
                    dark,
                ))
                .child(stat_card(
                    "压缩包大小",
                    format_bytes(summary.archive_size),
                    if summary.compressed_size.is_some() {
                        format!(
                            "数据区 {}",
                            format_bytes(summary.compressed_size.unwrap_or(0))
                        )
                    } else {
                        "RAR 未公开压缩大小".into()
                    },
                    true,
                    dark,
                )),
        )
}
fn column_header(title: &'static str, width: Option<f32>, dark: bool, grow: bool) -> El {
    let t = tok::theme(dark);
    let mut cell = small_text(title, 10.0, 650.0, t.text_secondary);
    if grow {
        cell = cell.grow(1.0);
    }
    if let Some(width) = width {
        cell = cell.w(width);
    }
    cell
}

fn entry_row(entry: &voidzip::archive::ArchiveEntry, dark: bool) -> El {
    let t = tok::theme(dark);
    let accent = tok::accent(ACCENT_INDEX, dark);
    let (tag, tag_color) = if entry.is_dir {
        ("DIR".to_owned(), accent)
    } else {
        match entry.path.rsplit('.').next() {
            Some(extension) if extension.len() <= 5 => {
                (extension.to_ascii_uppercase(), t.text_secondary)
            }
            _ => ("FILE".to_owned(), t.text_secondary),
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
        .min_h(38.0)
        .items_center()
        .gap(10.0)
        .px(8.0)
        .radius(radius::SM)
        .hover(t.hover)
        .child(
            el().size(28.0, 24.0)
                .radius(6.0)
                .center()
                .fill(tag_color.alpha(0.13))
                .child(small_text(tag, 8.5, 750.0, tag_color)),
        )
        .child(
            text(entry.path.clone())
                .font(TextStyle::new(11.5, 450.0))
                .color(if entry.is_dir { accent } else { t.text })
                .grow(1.0)
                .max_lines(1)
                .elide_middle(),
        )
        .child(small_text(size, 10.5, 450.0, t.text_secondary).w(92.0))
        .child(small_text(packed, 10.5, 450.0, t.text_secondary).w(92.0))
        .child(small_text(ratio, 10.5, 500.0, t.text_secondary).w(56.0))
        .child(if entry.encrypted {
            small_text("锁", 10.0, 700.0, accent).w(20.0)
        } else {
            el().w(20.0)
        })
}
fn archive_view(state: &AppState, summary: &ArchiveSummary, dark: bool) -> El {
    let t = tok::theme(dark);
    let mut list = col()
        .key("entry-list")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(1.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(18.0);
    if summary.entries.is_empty() {
        list = list.child(col().w_full().h(180.0).center().child(small_text(
            "这个压缩包没有条目",
            12.0,
            450.0,
            t.text_secondary,
        )));
    } else {
        for entry in &summary.entries {
            list = list.child(entry_row(entry, dark));
        }
    }

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(12.0)
        .child(archive_header(state, summary, dark))
        .child(
            row()
                .w_full()
                .h(24.0)
                .items_center()
                .gap(10.0)
                .px(8.0)
                .child(el().w(28.0))
                .child(column_header("条目名称", None, dark, true))
                .child(column_header("原始", Some(92.0), dark, false))
                .child(column_header("压缩", Some(92.0), dark, false))
                .child(column_header("占比", Some(56.0), dark, false))
                .child(el().w(20.0)),
        )
        .child(el().w_full().h(1.0).fill(t.separator))
        .child(list)
}
fn input_row(index: usize, path: &Path, dark: bool) -> El {
    let t = tok::theme(dark);
    let name = display_name(path);
    let kind = if path.is_dir() { "文件夹" } else { "文件" };
    row()
        .w_full()
        .h(42.0)
        .items_center()
        .gap(10.0)
        .padding(8.0)
        .radius(radius::SM)
        .hover(t.hover)
        .child(
            el().size(30.0, 26.0)
                .radius(7.0)
                .center()
                .fill(t.control_track)
                .child(small_text(
                    if path.is_dir() { "DIR" } else { "FILE" },
                    8.0,
                    700.0,
                    t.text_secondary,
                )),
        )
        .child(
            small_text(name, 11.5, 500.0, t.text)
                .grow(1.0)
                .max_lines(1)
                .elide_middle(),
        )
        .child(small_text(kind, 10.0, 450.0, t.text_secondary).w(54.0))
        .child(
            el().key(format!("remove-input-{index}"))
                .role("button")
                .label(format!("移除 {}", path.display()))
                .focusable(true)
                .cursor(Cursor::Pointer)
                .size(24.0, 24.0)
                .radius(6.0)
                .center()
                .hover(t.press)
                .child(small_text("×", 15.0, 500.0, t.text_secondary))
                .on_press(move |state: &mut AppState, _tx: &mut Tx| {
                    if index < state.create_inputs.len() {
                        state.create_inputs.remove(index);
                    }
                }),
        )
}
fn create_view(state: &AppState, dark: bool) -> El {
    let t = tok::theme(dark);
    let accent = tok::accent(ACCENT_INDEX, dark);
    let can_create = !state.create_inputs.is_empty() && !state.busy;

    let zip_active = state.create_format == ArchiveFormat::Zip;
    let sevenz_active = state.create_format == ArchiveFormat::SevenZ;
    let set_zip = |state: &mut AppState, _tx: &mut Tx| state.create_format = ArchiveFormat::Zip;
    let set_sevenz =
        |state: &mut AppState, _tx: &mut Tx| state.create_format = ArchiveFormat::SevenZ;
    let format_zip = if zip_active {
        primary_button("format-zip", "ZIP", dark, false, set_zip)
    } else {
        secondary_button("format-zip", "ZIP", dark, false, set_zip)
    };
    let format_sevenz = if sevenz_active {
        primary_button("format-7z", "7Z", dark, false, set_sevenz)
    } else {
        secondary_button("format-7z", "7Z", dark, false, set_sevenz)
    };

    let mut input_list = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(2.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(14.0);
    if state.create_inputs.is_empty() {
        input_list = input_list.child(
            col()
                .w_full()
                .h(190.0)
                .center()
                .gap(7.0)
                .child(small_text("还没有待压缩项目", 15.0, 650.0, t.text))
                .child(small_text(
                    "添加文件或文件夹后即可创建压缩包",
                    11.0,
                    400.0,
                    t.text_secondary,
                )),
        );
    } else {
        for (index, path) in state.create_inputs.iter().enumerate() {
            input_list = input_list.child(input_row(index, path, dark));
        }
    }

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(14.0)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(12.0)
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            text("新建压缩包")
                                .font(TextStyle::new(22.0, 720.0))
                                .color(t.text),
                        )
                        .child(small_text(
                            "选择格式与内容，然后保存到本地",
                            11.0,
                            400.0,
                            t.text_secondary,
                        )),
                )
                .child(small_text("格式", 10.0, 650.0, t.text_secondary))
                .child(format_zip)
                .child(format_sevenz),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(small_text(
                    format!("{} 个待压缩项目", state.create_inputs.len()),
                    11.0,
                    550.0,
                    accent,
                ))
                .child(el().grow(1.0))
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
                    secondary_button(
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
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(10.0)
                .radius(radius::MD)
                .fill(t.bg.alpha(0.28))
                .border(1.0, t.separator)
                .child(input_list),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .gap(10.0)
                .child(small_text(
                    if state.create_format.can_create() {
                        "压缩在后台执行，不会阻塞界面"
                    } else {
                        "当前格式只支持读取"
                    },
                    10.5,
                    400.0,
                    t.text_secondary,
                ))
                .child(el().grow(1.0))
                .child(primary_button(
                    "create-confirm",
                    "创建压缩包",
                    dark,
                    !can_create,
                    |state: &mut AppState, tx: &mut Tx| save_new_archive(state, tx),
                )),
        )
}
fn status_bar(state: &AppState, dark: bool) -> El {
    let t = tok::theme(dark);
    let accent = tok::accent(ACCENT_INDEX, dark);
    let (message, color) = if let Some(message) = &state.message {
        let color = match message.tone {
            MessageTone::Info => t.text_secondary,
            MessageTone::Success => accent,
            MessageTone::Error => Color {
                r: 0.95,
                g: 0.32,
                b: 0.34,
                a: 1.0,
            },
        };
        (message.text.clone(), color)
    } else if state.busy {
        let dots = ".".repeat((state.spinner_step % 4) as usize);
        (
            format!(
                "{}{}",
                state.task_label.as_deref().unwrap_or("处理中"),
                dots
            ),
            accent,
        )
    } else {
        ("就绪".into(), t.text_secondary)
    };

    let mut left = row()
        .items_center()
        .gap(8.0)
        .grow(1.0)
        .child(el().size(6.0, 6.0).radius(3.0).fill(if state.busy {
            accent
        } else {
            t.text_secondary
        }))
        .child(
            text(message)
                .font(TextStyle::new(10.5, 450.0))
                .color(color)
                .max_lines(1)
                .elide_middle(),
        );
    if state.last_output.is_some() {
        left = left.child(secondary_button(
            "reveal-output",
            "显示位置",
            dark,
            false,
            |state: &mut AppState, tx: &mut Tx| {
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
            },
        ));
    }

    row()
        .w_full()
        .h(30.0)
        .items_center()
        .gap(10.0)
        .px(2.0)
        .child(left)
        .child(small_text(
            "ZIP · 7Z · RAR    VZ 规划中",
            9.5,
            450.0,
            t.text_secondary,
        ))
}
fn view(state: &AppState, cx: &mut Cx<AppState>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);

    let content = match state.screen {
        Screen::Browse => match &state.summary {
            Some(summary) => archive_view(state, summary, dark),
            None => empty_browse(dark, state.drop_active),
        },
        Screen::Create => create_view(state, dark),
    };

    let workspace = col()
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .padding(16.0)
        .gap(12.0)
        .radius(14.0)
        .fill(t.card)
        .border(1.0, t.card_border)
        .child(content);

    let body = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(12.0)
        .child(sidebar(state, dark))
        .child(workspace);

    col()
        .w_full()
        .h_full()
        .padding(18.0)
        .gap(12.0)
        .fill(t.bg)
        .child(top_bar(state, dark))
        .child(body)
        .child(status_bar(state, dark))
        .on_drop_hover(|state: &mut AppState, over, _tx: &mut Tx| state.drop_active = over)
        .on_drop_files(|state: &mut AppState, files, _tx: &mut Tx| state.handle_drop(files))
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

fn main() {
    rune::set_app_id("dev.voidzip.app");
    let spec = AppSpec::<AppState> {
        min_size: Some((900.0, 600.0)),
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
        ],
        ..AppSpec::new("VoidZip", WINDOW_SIZE, AppState::new, view)
    };

    App::new(spec)
        .on_open_files(|state: &mut AppState, files, _| state.handle_drop(files))
        .run();
}

#[cfg(test)]
mod tests {
    use super::*;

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
