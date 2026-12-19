# VoidZip

简体中文 | [English](docs/README.en.md) | [हिन्दी](docs/README.hi.md) | [Español](docs/README.es.md) | [العربية](docs/README.ar.md) | [Français](docs/README.fr.md) | [বাংলা](docs/README.bn.md) | [Português (Brasil)](docs/README.pt-BR.md) | [Русский](docs/README.ru.md) | [اردو](docs/README.ur.md)

VoidZip 是一个使用 Rust 与 [Rune](https://github.com/anomalyco/rune) 构建的原生压缩软件。界面、归档引擎与后台任务均在本机运行，不上传文件。

## 当前能力

| 格式 | 浏览 | 解压 | 创建 | 后端 |
| --- | --- | --- | --- | --- |
| ZIP | 支持 | 支持 | 支持 | [`zip`](https://crates.io/crates/zip) |
| 7Z | 支持 | 支持 | 支持 | [`sevenz-rust2`](https://crates.io/crates/sevenz-rust2) |
| RAR | 支持 | 支持 | 暂不支持 | [`unrar`](https://crates.io/crates/unrar) |
| VZ | 支持 | 支持 | 支持 | 自研 VZ v2 原生后端（兼容读取 v1） |

RAR 只读是后端能力限制：`unrar` 不提供 RAR 创建接口。

## VZ v2 独有格式

VZ 是 VoidZip 的自研容器，完整二进制规范见 [`docs/VZ_FORMAT.md`](docs/VZ_FORMAT.md)。当前写入 VZ v2，读取器同时兼容旧版 VZ v1。

- **块级多算法**：启用块后可按 `block_size_mib` 切块；开启逐块自动选码时默认使用 **TOP4** 预设（LZMA2、Brotli、LZMA、PPMd），也可选择 **TOP2**（LZMA2、Brotli）或 **全量 8 算法**。候选算法在线程/内存预算内并行试压，共享当前最优字节上限；流式编码器输出达到/超过上限时立即中止，多线程 LZMA2 同时收到取消标志。若所有结果都没有变小，则回退为未过滤的 Stored 块。
- **3-bit 算法表**：每个块固定 3 bit 算法编码，按 LSB-first 紧密打包为 `ceil(block_count * 3 / 8)` 字节；Stored 使用独立块标志位，不占用算法槽。
- **VZ v2 紧凑索引**：块记录与条目记录改为 varint 紧凑布局；块逻辑/存储偏移由累计值推导，v2 条目偏移由文件顺序推导，路径使用前一条目的前缀编码。索引原始载荷在更小时自动用 Zstandard 压缩（小索引优先高压缩等级），并记录编码类型与解压长度。v1 的固定 40 字节块记录和 32 字节条目头仍可读取。
- **打包压缩算法**：默认 Zstd。关闭块、关闭逐块自动选码或写入 Stored 块的算法记录时使用该算法。
- **自动选块大小**：新建 VZ 页的块大小行提供“自动”按钮（无障碍标签“自动选块大小”）。后台对 1/2/4/8/…/4096 MiB 候选执行并行固定 LZMA2 代理搜索（筛选等级上限 6，仍包含真实 3-bit 表、块记录与索引），并在初始最优值附近做带 0.1% 置信度阈值的整数 MiB 局部细化；最终创建时按当前预设完整压缩并产生最终归档体积。
- **固实数据**：文件可先按扩展名排序（默认开启），再按 `solid_data_size_mib` 聚合固实组；启用块时在固实组内部按 `block_size_mib` 切块。
- **资源控制**：支持压缩等级 0-9、字典大小、CPU 线程数与内存预算；块任务与块内算法候选共享同一并发上限，worker 数受线程与内存预算共同约束。
- **算法专属参数**：LZMA/LZMA2 提供 `lc`/`lp`/`pb` 与 BT4/HC4 匹配器（Binary Tree 4-byte 默认开启）；Zstd 窗口对数、Brotli 窗口对数与 PPMd 阶数可调；DEFLATE 使用压缩等级，LZ4/Snappy 使用内置高速策略。
- **高级过滤器**：x86 同时尝试合并 BCJ2 与四路分流 BCJ2（MAIN/CALL/JUMP/RC 分别压缩）；v2 合并路径记录 `filtered_size`，v1 合并载荷在有界上限内恢复；ARM、ARM64、ARM Thumb、PowerPC、SPARC、IA-64、RISC-V 按 ELF/PE/Mach-O 架构选择对应 BCJ；音视频自动尝试 Delta。组合顺序固定为 Delta → BCJ/BCJ2，逆变换反向；只有实际存储更小时才采用。
- **规划优化**：按扩展名排序后，若块大小小于固实组上限且固实组确实需要分块，会在累计达到块大小 1/8 的扩展名边界优先封块，减少可执行文件、文本与媒体混入同一块；能放进单块的固实组保持单块。
- **设置持久化**：设置页包含“通用”“右键菜单”与“VZ 格式”三个分区。VZ 配置保存为当前用户 JSON（Windows 为 `%LOCALAPPDATA%\VoidZip\settings.json`），语言配置保存为 `language.json`，并用于新建 VZ、界面显示与右键“压缩为最小”。
- **安全读取**：校验文件头/索引/载荷 CRC 与每块存储和原始 CRC32；严格检查偏移、大小、3-bit 表长度、保留位、路径穿越、重复路径与平台大小写冲突；输出长度必须与声明一致。

### 压缩库选择

优先采用高性能 Rust 实现；对性能与成熟度关键、且已有广泛验证原生实现的 Zstd 使用官方原生 C 库：

| 算法 | 实现 |
| --- | --- |
| Zstd | `zstd` / `zstd-sys`（原生 zstd C 库，启用 `zstdmt`） |
| LZMA / LZMA2 | `lzma-rust2`（Rust，BT4/HC4、多线程 LZMA2） |
| DEFLATE | `flate2` + `zlib-rs`（Rust 后端） |
| Brotli | `brotli`（Rust） |
| LZ4 | `lz4_flex`（Rust，默认安全编解码） |
| Snappy | `snap`（Rust） |
| PPMd | `ppmd-rust`（Rust，`#![forbid(unsafe_code)]`） |
| CRC32 | `crc32fast`（Rust，SIMD 加速） |

## 官方 Rust 库

VZ 官方 Rust 库位于 [`crates/voidzip-vz`](crates/voidzip-vz/README.md)，包名为 `voidzip-vz`、库名为 `voidzip_vz`。VoidZip 应用、CLI 与基准示例直接依赖该库，VZ 实现与版本保持单一来源同步；公开 API 覆盖创建、读取、解压、无落盘校验、自动块大小推荐，以及 `format` / `options` 模块。

## 通用能力

- 原生文件选择器：打开 ZIP / 7Z / RAR / VZ，选择文件或文件夹创建归档。
- ZIP/7Z 可选自动择优：在线程上限内并行试压候选算法并选择最小归档，7Z 候选还会共享当前最优体积上限并在超额时提前中止；默认使用兼容的 DEFLATE / LZMA2，自动模式更慢，ZIP 极端算法可能降低第三方兼容性。
- 拖放：单个受支持归档会直接打开；其他文件或文件夹会进入新建压缩包流程。
- 后台压缩、解压与 VZ 自动块大小计算：界面保持可交互，完成后通过通道唤醒 Rune 状态循环。
- 归档条目浏览：路径、原始大小、压缩大小、压缩率、加密状态；VZ 显示原生容器标记。
- 安全解压：ZIP 使用封闭路径校验，7Z 使用后端安全路径拼接，RAR 使用后端的基目录解压接口，VZ 使用自研路径与 CRC 校验。
- 原子落盘：ZIP、7Z、VZ 创建均写入目标目录内的临时文件，`flush` + `sync_all` 后再原子替换；失败不会截断或破坏已有目标。
- 无落盘完整性校验：`voidzip test` 直接解码并校验压缩流/CRC，不生成临时解压目录。
- 解压目录自动避让：默认生成 `<归档名>`，已存在时生成 `<归档名> (2)`，不会静默覆盖已有目录。
- 重名顶层项目自动去重：例如 `same.txt` 与 `same (2).txt`。
- 10 种语言界面（简体中文、English、हिन्दी、Español、العربية、Français、বাংলা、Português (Brasil)、Русский、اردو），含阿拉伯语/乌尔都语 RTL 镜像布局；冷灰与琥珀视觉系统、顶部工作台导航、归档检查器、无头场景和基础可访问性语义。
- 快捷键：`Ctrl/⌘ + O` 打开归档，`Ctrl/⌘ + N` 进入新建页。

## 国际化（i18n）

- 界面、状态消息、设置页和文件对话框标题均从本地语言包读取；支持上表 10 种语言，可在 **设置 → 通用** 即时切换并自动保存到当前用户 `language.json`。
- 阿拉伯语与乌尔都语启用 RTL 布局镜像；技术名称（ZIP、7Z、VZ、LZMA2、BCJ2 等）保持标准写法。
- 翻译源文案位于 `locales/*.json`，源码通过 `src/i18n.rs` 的类型化语言枚举、占位符校验与英语/中文回退加载；不使用在线翻译服务。
- 可用环境变量 `VOIDZIP_LANG=zh-CN|en|hi|es|ar|fr|bn|pt-BR|ru|ur` 覆盖初始界面语言，便于自动化与截图验证。
- README 提供 10 种语言版本，语言切换入口位于文档顶部。

## 运行

```powershell
cargo run
```

Release 构建：

```powershell
cargo build --release
```

## 命令行（CLI）

`voidzip.exe` 同时提供无界面 CLI，与桌面应用共用同一套归档引擎、VZ 自动选块和并行压缩实现。

```powershell
# 创建 ZIP / 7Z / VZ（输出格式默认由扩展名推断）
voidzip create -o backup.zip photos/
voidzip create -o backup.7z --auto-best photos/
voidzip create -o backup.vz --vz-preset top4 --auto-block-size photos/

# 指定格式但省略 -o 时，自动在输入旁生成不重名的目标文件
voidzip create --format vz --auto-block-size photos/

# 机器可读 JSON、列目录、解压与无落盘完整性校验
voidzip create -o backup.vz --json photos/
voidzip list backup.vz --json
voidzip extract backup.vz -o restore/
voidzip test backup.vz
voidzip --help
voidzip create --help
```

- 退出码：`0` 成功，`1` 运行/归档错误，`2` 参数用法错误；管道提前关闭 (`BrokenPipe`) 视为正常结束。
- VZ 参数：`--vz-preset top2|top4|full`、`--block-size <MiB>`、`--auto-block-size`、`--no-blocks`、`--solid-size`、`--dictionary`、`--level`、`--threads`、`--memory`、`--archive-codec`、`--no-filters`、`--no-extension-sort`、`--no-bt4`。
- ZIP/7Z 自动择优最多分别使用 4 / 2 个受 CPU 并行度约束的候选 worker；7Z 限制并发并在共享最优体积上限内提前中止超额候选，以控制 LZMA2/PPMd 内存峰值。桌面“压缩为最小”会并行生成 ZIP、7Z、VZ 候选，最后原子复制最小结果。

### Windows 右键菜单

Windows 10- 的经典菜单与 Windows 11 的 Explorer Command 菜单共用原生 `IExplorerCommand` 扩展。启用脚本会先构建应用和 `voidzip_shell.dll`，再把菜单与 COM 类写入当前用户的 `HKEY_CURRENT_USER\Software\Classes`：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/install-shell-menu.ps1
```

也可以在应用顶部进入 **设置 → 右键菜单** 管理总开关、四个子命令显示开关、“应用配置”和“打开应用目录”。应用设置同时提供 **VZ 格式** 分区管理全部 VZ 参数，不需要手工编辑注册表或 JSON。

启用后，在资源管理器中选中一个或多个文件/文件夹并右键，会出现 **VoidZip** 子菜单：

- **打开压缩界面**：打开打包页并预填所选项目。
- **压缩为 ZIP**：在所选位置创建标准 ZIP。
- **压缩为 7Z**：在所选位置创建标准 7Z。
- **压缩为最小**：分别试压 ZIP、7Z 与 VZ 的自动择优结果，保留更小的文件；VZ 候选使用已保存的 VZ 配置。

自动生成的压缩包遇到同名文件时会追加 ` (2)`，不会覆盖已有归档。应用和脚本都只写入当前用户配置，不修改系统级注册表，也不需要管理员权限。

移除菜单：

```powershell
powershell -ExecutionPolicy Bypass -File scripts/uninstall-shell-menu.ps1
```

如果菜单没有立即出现，重新打开资源管理器窗口即可。`voidzip.exe` 与 `voidzip_shell.dll` 必须保持在同一个目录。

Rune 固定在提交 `ac6d27555f25efcffcc41497b37015dd3c9a1e0d`，并通过根 `Cargo.toml` 中同版本的 `[patch.crates-io]` 锁定对应分支依赖。

### Windows 链接说明

`unrar_sys 0.5.8` 在 Windows 上会引用注册表和加密服务 API，但未声明 `advapi32`。`build.rs` 只补充这一个系统链接库，不改动第三方源码。

## 验证

```powershell
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo test --bin voidzip minimum_window_and_large_text_have_no_fixed_element_overflow
cargo test --bin voidzip all_languages_render_without_fixed_overflow_at_minimum_window
```

每次修改界面后必须运行最小窗口 + 125% 文本溢出门禁；测试覆盖空态、归档、打包、ZIP 自动模式、VZ 打包、加载、错误、右键设置、语言设置页，并逐一用 10 种语言检查固定尺寸元素不溢出。另外已使用 Rune 无头渲染检查 `1180×780` 与 `960×640 + 125%` 的 `create-vz`、`settings-vz` 截图。

测试覆盖：

- ZIP、7Z 创建、列目录、解压往返。
- VZ 统一 API 创建/列目录/解压往返、8 种算法逐一往返、BCJ2/Delta/组合过滤往返、3-bit 算法表跨字节与填充位校验、固实分组与扩展名排序、块禁用时自定义 LZMA2、自动块大小结果、路径穿越与损坏拒绝。
- VZ 自动选码：TOP2/TOP4/全量预设往返与文件头记录、所有编码器在共享上限下的取消路径、16 KiB 检查点与提前终止、不可压缩数据回退 Stored。
- RAR 实际测试归档的列目录和解压。
- 所有格式的无落盘完整性校验、ZIP 路径穿越拦截、失败创建保留旧目标、原子替换与临时文件清理。
- CLI 参数解析、帮助/版本、JSON 输出、ZIP/7Z/VZ 往返、自动选块与 0/1/2 退出码。
- 同名顶层项目去重、解压目录避让和扩展名规范化。
- 右键菜单任务构造、设置页交互保存与 VZ 配置 JSON 往返。

Rune 无头渲染：

```powershell
cargo run -- --snap artifacts/archive.png --scene archive
cargo run -- --snap artifacts/create.png --scene create
cargo run -- --snap artifacts/create-vz.png --scene create-vz
cargo run -- --snap artifacts/settings-vz.png --scene settings-vz
```

可用场景：`empty`、`archive`、`create`、`create-auto`、`create-vz`、`create-long`、`settings`、`settings-general`、`settings-off`、`settings-vz`、`busy`、`loading`、`error`。

VZ 基准示例会先执行自动选块大小，再按选中的块大小创建并校验归档：

```powershell
cargo run --release --example vz_bench -- <input> <output.vz> [threads] [top2|top4|full]
```

## 结构

```text
src/
  archive.rs             # 格式识别、统一 API、原子持久化、完整性校验与测试
  archive/parallel.rs    # ZIP/7Z 自动择优共享的有界并行 worker 池
  archive/zip.rs         # ZIP 后端（原子创建、并行择优、无落盘校验）
  archive/sevenz.rs      # 7Z 后端（原子创建、并行择优、无落盘校验）
  archive/rar.rs         # RAR 只读后端（列目录、解压、校验）
  cli.rs                 # 手写参数解析、JSON 输出、CLI 子命令与测试
  app_settings.rs        # 当前用户 VZ 与语言配置加载/原子保存
  i18n.rs                # 10 语言枚举、嵌入式目录、占位符格式化与 RTL 元数据
  shell_menu.rs          # Windows HKCU 右键菜单注册/移除
  main.rs                # CLI 入口、Rune 应用、文件对话框、后台任务和界面
  lib.rs                 # 可测试归档库与 CLI 入口
crates/voidzip-vz/
  Cargo.toml           # 官方 VZ crate 清单与依赖
  src/lib.rs           # 创建/读取/解压/校验、选项、错误与公开 API
  src/options.rs       # VZ 配置、算法枚举与搜索预设
  src/format.rs        # 文件头、索引、3-bit 表、CRC 与校验
  src/codec.rs         # 8 种块算法、受限 writer 与取消
  src/filter.rs        # BCJ、BCJ2、Delta 与文件类型检测
  src/planner.rs       # 扩展名排序、固实分组与块规划
docs/VZ_FORMAT.md        # VZ v2 二进制格式规范（兼容读取 v1）
locales/                 # 9 份人工撰写译文目录（简体中文为源文案）
docs/README.*.md         # 另外 9 种语言的 README 译文
windows/shell/           # 独立 Rust IExplorerCommand Shell 扩展
scripts/                 # 右键菜单启用/移除脚本
```

设计原则：UI 只依赖 `voidzip::archive` 的格式中立接口；VZ 实现位于 `voidzip-vz` crate，由应用、CLI 与示例共享，其他格式细节留在各自模块。

## 已知限制

- 暂未实现密码输入框，加密归档会由后端返回错误。
- VZ v2 暂不包含加密、分卷、恢复记录或归档内可编辑；读取器兼容 v1/v2，写入器只写 v2，并继续拒绝未知版本、标志与无效保留位。
- 暂未实现归档内编辑、单条选择解压和精确进度百分比。
- 符号链接在创建与解压时会被明确拒绝，避免路径逃逸。
- 解压在 Windows/macOS 会额外拒绝仅大小写不同的路径条目，避免覆盖。
- Rune 预发布文本栈会对中日韩文本输出 ICU 分词模型告警；字形、RTL 与 10 语言最小窗口布局均已验证正常，该日志属于上游问题。
