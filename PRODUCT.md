# Product

<!-- impeccable:product-schema 1 -->

<!-- 用户访谈工具在本次会话中不可用；标 [推断] 的条目来自明确 brief、仓库实现与 README。 -->

## Platform

adaptive

## Users

[推断] 首要用户是需要在桌面环境中打开、创建和解压本地归档文件的普通用户。

用户细分仍是开放决策：普通桌面用户、开发者/重度归档用户，或两类用户并重尚未确认。产品应优先支持从文件管理器拖放文件、快速查看归档内容并安全解压的工作方式。

## Product Purpose

VoidZip 是一个使用 Rust 与 Rune 构建的原生压缩软件。它让用户在本地统一浏览、创建和解压常见归档格式，并通过自研 VZ 格式提供块级多算法压缩能力，所有文件处理都保持在设备上。

成功意味着用户无需切换多个工具，就能可靠完成 ZIP、7Z、RAR 与 VZ 的核心归档任务，同时清楚理解各格式边界与 VZ 的压缩策略。

## Positioning

本地优先的多格式统一归档工具，并通过自研 VZ v2 形成差异化：TOP2/TOP4/全量预设在块内并行试压并在超标时立即取消、逐块 3-bit 算法记录、固实分组、可逆 BCJ2/Delta 预处理，以及可验证的自动块大小选择。

## Operating Context

- 桌面应用，使用原生窗口、文件选择器和拖放操作。
- 主要处理用户机器上的文件、文件夹、压缩包和解压目录。
- 文件不经过云端服务。
- 界面支持 10 种语言（简体中文、English、हिन्दी、Español、العربية、Français、বাংলা、Português (Brasil)、Русский、اردو），阿拉伯语和乌尔都语使用 RTL 布局。
- Rune 提供 Windows、macOS、Linux 等平台能力；首发平台优先级尚未确认。
- VZ 设置保存于当前用户 JSON：Windows 为 `%LOCALAPPDATA%\VoidZip\settings.json`；界面语言保存为同目录 `language.json`；其他平台使用各自用户配置目录。

## Capabilities and Constraints

已确认能力：

- ZIP：浏览、解压、创建，使用 `zip`。
- 7Z：浏览、解压、创建，使用 `sevenz-rust2`。
- RAR：浏览、解压，使用 `unrar`；因后端限制不能创建。
- VZ v2：浏览、解压、创建，自研容器，格式规范见 `docs/VZ_FORMAT.md`；读取器兼容旧版 v1。
  - 支持启用块、块大小（MiB）、逐块自动选择最高压缩率、打包压缩算法（默认 Zstd）。
  - 自动选码提供 TOP2（LZMA2 + Brotli）、TOP4（默认，再加 LZMA + PPMd）和全量 8 算法三种预设；候选算法在块内多线程并行，共享当前最优字节上限，达到/超过上限即提前取消，多线程 LZMA2 使用同一取消标志。
  - 8 种块算法：Zstd、LZMA、LZMA2、DEFLATE、Brotli、LZ4、Snappy、PPMd；每块算法编码恰好 3 bit，LSB-first 打包；Stored 使用独立块标志位。
  - “自动”块大小按钮在后台执行两阶段搜索：并行固定 LZMA2（等级上限 6）候选筛选并在最优值附近做带 0.1% 置信度阈值的整数 MiB 局部细化；所有代理归档都计入压缩收益、3-bit 算法表、块/条目索引与文件头开销，最终创建再按当前预设完整压缩，基准示例同样先自动选块大小再创建最终归档。
  - 支持压缩等级、字典大小、固实数据大小、CPU 线程数、内存预算；worker 并发受线程与内存共同约束。
  - 算法参数：LZMA/LZMA2 `lc`/`lp`/`pb` 与 BT4/HC4；Zstd 窗口对数、Brotli 窗口对数、PPMd 阶数；DEFLATE 使用压缩等级，LZ4/Snappy 使用高速内置策略。
  - 高级选项：BCJ2 自动尝试（可执行文件检测）、Delta 自动尝试（音视频检测）、按扩展名排序、Binary Tree 4-byte，默认开启。
  - 过滤链固定为 Delta → BCJ2，逆变换固定为 BCJ2 → Delta；只有过滤压缩后更小时才采用，否则回退为 Stored。
  - v2 索引原始载荷在更小时可选 Zstandard 压缩；块记录与条目记录使用 varint 紧凑布局，v2 条目偏移顺序推导并使用路径前缀编码，保留 v1 固定记录读取兼容。
  - x86 自动比较合并 BCJ2 与四路分流 BCJ2，v2 合并块携带 `filtered_size` 并兼容恢复 v1 合并载荷；ARM/ARM64/ARM Thumb/PowerPC/SPARC/IA-64/RISC-V 使用架构 BCJ；块规划在扩展名边界优先封块以减少内容混杂。
  - 读取校验文件头/索引/载荷/块 CRC32、3-bit 表填充位、连续偏移、大小上限、路径穿越与重复路径；输出长度精确校验。
  - 性能库策略：Zstd 使用经过广泛验证的原生 C 库，LZMA/LZMA2、Brotli、LZ4、Snappy、PPMd 与 zlib-rs DEFLATE 使用高性能 Rust 实现。
- 原生文件选择器、拖放、后台压缩/解压。
- 可选自动择优：实际试压当前格式的候选算法并选择最小归档；默认仍使用 DEFLATE/LZMA2，自动模式更慢。
- 解压目录自动避让同名目录，不静默覆盖。
- ZIP 路径穿越校验，7Z/RAR 使用安全路径处理，VZ 使用自研路径与大小写冲突校验；符号链接当前拒绝。
- 重名顶层项目自动去重。
- 快捷键：Ctrl/Command + O 打开归档，Ctrl/Command + N 新建。
- Windows 资源管理器右键菜单：应用内设置页可管理总开关与四项子命令（打开压缩界面、压缩为 ZIP、压缩为 7Z、压缩为最小），使用当前用户 HKCU 的 IExplorerCommand；“压缩为最小”比较 ZIP、7Z、VZ 并让 VZ 使用已保存配置。
- 设置页分区：“通用”“右键菜单”和“VZ 格式”。“通用”可即时切换 10 种语言并持久化，阿拉伯语/乌尔都语启用 RTL 镜像。
- i18n：本地嵌入 `locales/*.json` 人工翻译目录，源文案通过 `src/i18n.rs` 加载；支持占位符一致性测试、英语/中文回退和 `VOIDZIP_LANG` 覆盖。界面在 960×640 + 125% 文本缩放及全部 10 种语言下保持无固定元素溢出。

开放决策：

- VZ 的加密、分卷、恢复记录与归档内编辑。
- 密码输入与加密归档工作流。
- 单文件选择性解压和精确进度展示。
- 首发操作系统与移动端适配范围。
- 是否在资源管理器右键菜单增加单独的“压缩为 VZ”命令（当前通过新建页选择 VZ）。

## Brand Commitments

- 产品名：VoidZip。
- 本地处理、不上传文件是已表达的产品承诺。
- 界面支持 10 种语言，阿拉伯语与乌尔都语正确镜像 RTL；技术名称保持标准写法。
- 只把已经实现并经过测试的 VZ 能力描述为可用功能。

## Evidence on Hand

- README.md 与 `docs/README.*.md`：10 种语言的完整项目说明、能力矩阵、i18n、CLI、验证与结构。
- docs/VZ_FORMAT.md：VZ v2 文件头、压缩/紧凑索引、3-bit 算法表、块记录、过滤器、压缩策略与安全规范。
- crates/voidzip-vz/：VZ 官方 Rust 库，包含选项、格式、编解码、过滤器、规划、创建/读取/解压实现及测试；VoidZip 应用与 CLI 直接依赖。
- src/app_settings.rs：当前用户 VZ 与语言配置持久化。
- src/i18n.rs、locales/：10 语言枚举、目录加载、占位符格式化、RTL 元数据与翻译数据。
- src/archive.rs、archive/zip.rs、archive/sevenz.rs、archive/rar.rs：格式识别、统一归档 API 与各后端能力事实。
- src/main.rs：Rune UI、文件对话框、后台任务、设置页与界面测试。
- windows/shell、scripts/：Windows 右键菜单扩展与启用/移除脚本。
- tests/fixtures/version.rar：RAR 实际回归测试归档。
- artifacts/create-vz.png、artifacts/create-vz-min.png、artifacts/settings-vz.png、artifacts/settings-vz-min.png：标准与最小窗口 + 125% 文本缩放的 VZ 界面渲染证据。
- 没有已确认的用户访谈、真实用户测试、外部品牌资产或市场声明。

## Product Principles

1. 本地优先：归档内容默认留在用户设备上。
2. 默认安全：不可信归档的路径、大小与校验和必须明确校验；符号链接拒绝。
3. 格式统一：用户面对一致的工作流，格式差异只在必要处披露。
4. 边界透明：只读、未实现和受限能力必须直接说明；VZ 回退为 Stored 时不伪装成已压缩。
5. 后台完成任务：长耗时压缩、解压和自动块大小比较不应冻结界面。
6. 可解释压缩：每次自动选择都基于实际输出大小；算法表字节与资源预算在界面中可见。

## Accessibility & Inclusion

正式的 WCAG 或平台无障碍标准尚未确认。当前实现已有键盘焦点、焦点环、基础可访问性语义、明确按钮标签（如“自动选块大小”）、RTL 镜像、10 语言最小窗口无溢出测试和无头交互测试；后续界面变更应保留这些能力，并继续支持键盘操作与清晰状态反馈。
