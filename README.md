# VoidZip

VoidZip 是一个使用 Rust 与 [Rune](https://github.com/anomalyco/rune) 构建的原生压缩软件。界面、归档引擎与后台任务均在本机运行，不上传文件。

## 当前能力

| 格式 | 浏览 | 解压 | 创建 | 后端 |
| --- | --- | --- | --- | --- |
| ZIP | 支持 | 支持 | 支持 | [`zip`](https://crates.io/crates/zip) |
| 7Z | 支持 | 支持 | 支持 | [`sevenz-rust2`](https://crates.io/crates/sevenz-rust2) |
| RAR | 支持 | 支持 | 暂不支持 | [`unrar`](https://crates.io/crates/unrar) |
| VZ | 规划中 | 规划中 | 规划中 | 自研格式，后续实现 |

RAR 只读是后端能力限制：`unrar` 不提供 RAR 创建接口。VZ 尚未写入伪实现，当前界面仅展示路线图状态。

## 已实现

- 原生文件选择器：打开 ZIP / 7Z / RAR，选择文件或文件夹创建归档。
- 可选自动择优：实际试压候选算法并选择最小归档；默认使用兼容的 DEFLATE / LZMA2，自动模式更慢，ZIP 极端算法可能降低第三方兼容性。
- 拖放：单个受支持归档会直接打开；其他文件或文件夹会进入新建压缩包流程。
- 后台压缩与解压：界面保持可交互，完成后通过通道唤醒 Rune 状态循环。
- 归档条目浏览：路径、原始大小、压缩大小、压缩率、加密状态。
- 安全解压：ZIP 使用封闭路径校验，7Z 使用后端安全路径拼接，RAR 使用后端的基目录解压接口。
- 解压目录自动避让：默认生成 `<归档名>`，已存在时生成 `<归档名> (2)`，不会静默覆盖已有目录。
- 重名顶层项目自动去重：例如 `same.txt` 与 `same (2).txt`。
- 中文界面、冷灰与琥珀视觉系统、顶部工作台导航、归档检查器、无头场景和基础可访问性语义。
- 快捷键：`Ctrl/⌘ + O` 打开归档，`Ctrl/⌘ + N` 进入新建页。

## 运行

```powershell
cargo run
```

Release 构建：

```powershell
cargo build --release
```

### Windows 右键菜单

Windows 10- 的经典菜单与 Windows 11 的 Explorer Command 菜单共用原生 `IExplorerCommand` 扩展。启用脚本会先构建应用和 `voidzip_shell.dll`，再把菜单与 COM 类写入当前用户的 `HKEY_CURRENT_USER\Software\Classes`：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/install-shell-menu.ps1
```

也可以在应用顶部进入 **设置** 页管理右键菜单：总开关、四个子命令显示开关、“应用配置”和“打开应用目录”都在应用内完成，不需要手工编辑注册表。

启用后，在资源管理器中选中一个或多个文件/文件夹并右键，会出现 **VoidZip** 子菜单：

- **打开压缩界面**：打开打包页并预填所选项目。
- **压缩为 ZIP**：在所选位置创建标准 ZIP。
- **压缩为 7Z**：在所选位置创建标准 7Z。
- **压缩为最小**：分别试压 ZIP 与 7Z 的自动择优结果，保留更小的文件。

自动生成的压缩包遇到同名文件时会追加 ` (2)`，不会覆盖已有归档。应用和脚本都只写入当前用户配置，不修改系统级注册表，也不需要管理员权限。

移除菜单：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/uninstall-shell-menu.ps1
```

如果菜单没有立即出现，重新打开资源管理器窗口即可。`voidzip.exe` 与 `voidzip_shell.dll` 必须保持在同一个目录。

Rune 固定在 `dev` 提交 `ac6d27555f25efcffcc41497b37015dd3c9a1e0d`，并通过根 `Cargo.toml` 中同版本的 `[patch.crates-io]` 锁定对应分支依赖。

### Windows 链接说明

`unrar_sys 0.5.8` 在 Windows 上会引用注册表和加密服务 API，但未声明 `advapi32`。`build.rs` 只补充这一个系统链接库，不改动第三方源码。

## 验证

```powershell
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo test --bin voidzip minimum_window_and_large_text_have_no_fixed_element_overflow
```

每次修改界面后必须运行最小窗口 + 125% 文本溢出门禁；该测试覆盖空态、归档、打包、加载和错误状态。

测试覆盖：

- ZIP、7z 创建、列目录、解压往返。
- RAR 实际测试归档的列目录和解压。
- ZIP 路径穿越拦截。
- 同名顶层项目去重。
- 解压目录避让和扩展名规范化。

Rune 无头渲染：

```powershell
cargo run -- --snap artifacts/archive.png --scene archive
cargo run -- --snap artifacts/create.png --scene create
```

可用场景：`empty`、`archive`、`create`、`create-auto`、`settings`、`settings-off`、`busy`、`loading`、`error`、`create-long`。

## 结构

```text
src/
  archive.rs          # 格式识别、统一归档 API、输入遍历与安全测试
  archive/zip.rs      # ZIP 后端
  archive/sevenz.rs   # 7Z 后端
  archive/rar.rs      # RAR 只读后端
  shell_menu.rs       # Windows HKCU 右键菜单注册/移除
  main.rs             # Rune 应用、文件对话框、后台任务和界面
  lib.rs              # 可测试归档库入口
windows/shell/        # 独立 Rust IExplorerCommand Shell 扩展
scripts/              # 右键菜单启用/移除脚本
```

设计原则：UI 只依赖 `voidzip::archive` 的格式中立接口；后端细节留在各自模块。这样后续加入 VZ 时无需把格式特例散落到界面层。

## VZ 后续方向

1. 定义容器头、版本、能力位、条目表和校验和。
2. 支持流式写入、增量索引、分卷与恢复记录。
3. 保持统一解压 API，并加入 VZ 专属完整性检查。
4. 在格式稳定后再决定压缩算法与加密方案，避免提前固化未验证的设计。

## 已知限制

- 暂未实现密码输入框，加密归档会由后端返回错误。
- 暂未实现归档内编辑、单条选择解压和精确进度百分比。
- 符号链接在创建与解压时会被明确拒绝，避免路径逃逸。
- Rune 预发布文本栈会对中日韩文本输出 ICU 分词模型告警；字形和布局正常，属于上游日志问题。
