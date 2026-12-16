# VoidZip VZ v1 格式规范

VZ 是 VoidZip 的自研本地归档格式。v1 的目标是：可完整往返、块级独立压缩、逐块 3-bit 算法记录、可选固实分组、可逆预处理过滤器，以及明确的损坏与路径安全边界。

本文档描述当前实现。所有整数均为小端序（little-endian），CRC32 使用 IEEE 802.3 多项式（`crc32fast`）。

## 1. 总体布局

```text
+------------------------------+ 0
| 64 字节文件头                |
+------------------------------+ 64 = data_offset
| 连续数据区（各块压缩后字节） |
+------------------------------+ index_offset
| 索引（索引头 + 载荷）        |
+------------------------------+ 文件末尾
```

文件头中的 `data_offset` 固定为 64。数据区由块记录按顺序描述，不插入分隔符；块记录保存在尾部索引中。文件末尾必须与 `index_offset + index_length` 完全相等，不接受尾随垃圾数据。

## 2. 文件头（64 字节）

| 偏移 | 长度 | 字段 | 说明 |
| ---: | ---: | --- | --- |
| 0 | 8 | `magic` | ASCII `VOIDZIP\0` |
| 8 | 2 | `version` | `1` |
| 10 | 2 | `header_len` | `64` |
| 12 | 4 | `flags` | 见下表 |
| 16 | 8 | `data_offset` | 固定为 `64` |
| 24 | 8 | `data_length` | 数据区总字节数 |
| 32 | 8 | `index_offset` | `data_offset + data_length` |
| 40 | 8 | `index_length` | 索引总字节数，至少为 20 |
| 48 | 4 | `index_crc32` | 整个索引字节的 CRC32 |
| 52 | 4 | `header_crc32` | 文件头前 52 字节的 CRC32 |
| 56 | 8 | `reserved` | 必须全为 0 |

`flags` 位定义：

| 位 | 含义 |
| ---: | --- |
| 0 | `block_enabled`：是否启用块切分 |
| 1 | `auto_block_codec`：是否逐块自动选择预设中的最小结果 |
| 2 | `extension_sort`：创建时是否按扩展名排序 |
| 3 | `bcj2_auto`：可执行文件自动尝试 BCJ2 |
| 4 | `delta_auto`：音视频自动尝试 Delta |
| 5 | `bt4`：LZMA/LZMA2 使用 Binary Tree 4-byte 匹配器 |
| 6-7 | `search_preset`：`0` = 全量 8 算法（旧归档兼容值），`1` = TOP2，`2` = TOP4（默认），`3` = 非法 |
| 8-31 | 保留，写入 0，读取时未知位拒绝 |

文件头 `flags` 必须与索引设置一致。`search_preset` 仅占用文件头 bits 6-7，不增加索引载荷长度；旧归档的保留位为 0，因此继续表示原来的全量 8 算法行为。

## 3. 索引

### 3.1 索引头（20 字节）

| 偏移 | 长度 | 字段 | 说明 |
| ---: | ---: | --- | --- |
| 0 | 8 | `magic` | ASCII `VZINDEX\0` |
| 8 | 2 | `version` | `1` |
| 10 | 2 | `header_len` | `20` |
| 12 | 4 | `payload_len` | 载荷字节数 |
| 16 | 4 | `payload_crc32` | 载荷字节的 CRC32 |

索引完整字节的 CRC32 保存于文件头 `index_crc32`。读取时先验证索引整体 CRC，再验证载荷 CRC。

### 3.2 索引载荷：设置（42 字节）

| 载荷偏移 | 长度 | 字段 |
| ---: | ---: | --- |
| 0 | 1 | `archive_codec`（编码见 4.1） |
| 1 | 1 | `compression_level`，0-9 |
| 2 | 1 | `block_enabled`，0/1 |
| 3 | 1 | `auto_block_codec`，0/1 |
| 4 | 1 | `extension_sort`，0/1 |
| 5 | 1 | `bcj2_auto`，0/1 |
| 6 | 1 | `delta_auto`，0/1 |
| 7 | 1 | `bt4`，0/1 |
| 8 | 1 | `lzma_lc`，0-4 |
| 9 | 1 | `lzma_lp`，0-4，且 `lc + lp <= 4` |
| 10 | 1 | `lzma_pb`，0-4 |
| 11 | 1 | `zstd_window_log`，10-27 |
| 12 | 1 | `brotli_lgwin`，10-24 |
| 13 | 1 | `ppmd_order`，2-16 |
| 14 | 8 | `block_size_mib`，1-4096 |
| 22 | 4 | `dictionary_size_mib`，1-1024 |
| 26 | 8 | `solid_data_size_mib`，1-4096 |
| 34 | 2 | `threads`，1-256 |
| 36 | 4 | `memory_mib`，64-65536 |
| 40 | 2 | `delta_distance`，1-256 |

### 3.3 数量与 3-bit 算法表

紧接设置之后：

1. `entry_count: u32`
2. `block_count: u32`
3. `codec_table_len: u32`
4. `codec_table[codec_table_len]`
5. `block_count` 条固定 40 字节块记录
6. `entry_count` 条变长条目记录

`codec_table_len` 必须严格等于：

```text
ceil(block_count * 3 / 8)
```

每个块占用 3 bit，按“最低位优先”（LSB-first）紧密排列。跨字节时，第一个字节保存低位，剩余高位写入下一个字节。未使用的尾部填充位必须为 0。

### 3.4 块记录（固定 40 字节）

| 偏移 | 长度 | 字段 | 说明 |
| ---: | ---: | --- | --- |
| 0 | 8 | `logical_offset` | 在未压缩逻辑数据流中的连续偏移 |
| 8 | 8 | `raw_size` | 块原始字节数 |
| 16 | 8 | `stored_size` | 数据区中实际存储字节数，必须不大于 `raw_size` |
| 24 | 4 | `raw_crc32` | 原始块字节 CRC32 |
| 28 | 4 | `stored_crc32` | 存储块字节 CRC32 |
| 32 | 1 | `flow_flags` | 见下表 |
| 33 | 1 | `codec_prop` | LZMA 属性字节；其他算法写 0 |
| 34 | 2 | `delta_distance` | Delta 启用时为 1-256，否则写 0 |
| 36 | 4 | `reserved` | 必须全为 0 |

`flow_flags`：

| 位 | 含义 |
| ---: | --- |
| 0 | `stored`：块内容原样存储，不经过编解码器 |
| 1 | `bcj2`：应用了 BCJ2 预处理 |
| 2 | `delta`：应用了 Delta 预处理 |
| 3-7 | 保留，写入 0，读取时拒绝 |

约束：

- 算法编码始终占用 3-bit 表中对应槽位。`stored` 是独立标志位，不占用算法编码，因此 8 种算法恰好填满 3 bit。
- `stored` 块必须无过滤器、`stored_size == raw_size`，其 3-bit 槽位记录尝试或默认的打包算法，解压时忽略该槽位。
- 压缩块的 `stored_size` 必须严格小于 `raw_size`；若压缩结果没有变小，创建器回退为未过滤的 Stored 块。
- 块 `logical_offset` 必须从 0 连续递增，所有 `raw_size` 之和等于所有文件条目大小之和。
- 块 `stored_size` 之和必须等于 `data_length`。

### 3.5 条目记录

每条记录由 32 字节固定头和 UTF-8 路径组成：

| 偏移 | 长度 | 字段 | 说明 |
| ---: | ---: | --- | --- |
| 0 | 4 | `path_len` | 路径字节数，必须大于 0 |
| 4 | 1 | `is_dir` | 0/1 |
| 5 | 3 | `reserved` | 必须全为 0 |
| 8 | 8 | `size` | 文件原始大小；目录必须为 0 |
| 16 | 8 | `data_offset` | 文件在逻辑未压缩流中的起始偏移 |
| 24 | 8 | `modified_unix_secs` | Unix 秒；未知为负数 |
| 32 | `path_len` | `path` | 正斜杠分隔的 UTF-8 相对路径 |

路径不能以 `/` 开头或结尾，不能包含 `\`、NUL、空路径段、`.`、`..` 或 `:`。目录 `size` 必须为 0；非零文件区间必须在逻辑数据流内且互不重叠。当前创建器写出的路径无尾斜杠，解压时目录位置包含隐式父目录。Windows/macOS 解压前额外检查大小写折叠后的路径冲突，避免覆盖。

## 4. 算法与压缩策略

### 4.1 3-bit 算法编码

| 编码 | 算法 |
| ---: | --- |
| 0 | Zstd |
| 1 | LZMA |
| 2 | LZMA2 |
| 3 | DEFLATE（原始 deflate，无 zlib 头） |
| 4 | Brotli |
| 5 | LZ4（原始 block） |
| 6 | Snappy（raw block） |
| 7 | PPMd（PPMd7 var.H） |

`archive_codec` 默认值为 0（Zstd）。关闭块、关闭逐块自动选码或写入 Stored 块时使用该算法记录。

### 4.2 压缩库实现

| 算法 | 依赖 | 实现语言 | 说明 |
| --- | --- | --- | --- |
| Zstd | `zstd 0.14.5`（启用 `zstdmt`） | 原生 C（zstd） | 高吞吐；Zstd 原生库成熟度与速度优先 |
| LZMA / LZMA2 | `lzma-rust2 0.26.1` | Rust | 支持字典、lc/lp/pb、BT4/HC4、多线程 LZMA2 |
| DEFLATE | `flate2 1.1.9` + `zlib-rs` | Rust | 安全、高性能 Rust 后端 |
| Brotli | `brotli 9.1.5` | Rust | 质量与窗口可配置 |
| LZ4 | `lz4_flex 0.14.2` | Rust | 默认启用 safe encode/decode |
| Snappy | `snap 1.1.2` | Rust | 原生 raw Snappy |
| PPMd | `ppmd-rust 1.6.0` | Rust | 禁止 `unsafe`，支持 PPMd7 阶数与内存参数 |
| CRC32 | `crc32fast 1.5.0` | Rust | SIMD 加速 |

### 4.3 排序、固实分组与块切分

1. 当 `extension_sort = 1` 时，文件按小写扩展名、再按完整归档路径稳定排序；目录条目仍保留各自路径元数据。
2. 文件数据按该顺序拼成逻辑流，并按 `solid_data_size_mib` 上限聚合为固实组；超过上限的文件可跨多个固实组连续存放。
3. 当 `block_enabled = 1` 时，每个固实组内部按 `block_size_mib` 切成块，块不跨固实组。
4. 当 `block_enabled = 0` 时，每个固实组作为一个块，使用 `archive_codec` 压缩。

### 4.4 逐块自动选码

当 `block_enabled && auto_block_codec` 时，每个块按 `search_preset` 选择候选集合：

| 预设 | 候选（按压缩率评估顺序） |
| --- | --- |
| TOP2 | LZMA2、Brotli |
| TOP4（默认） | LZMA2、Brotli、LZMA、PPMd |
| 全量 | LZMA2、Brotli、LZMA、PPMd、Zstd、DEFLATE、LZ4、Snappy |

每个候选还会尝试可用过滤器组合：无过滤器、BCJ2、Delta，以及 Delta + BCJ2 组合。过滤器批次共享同一最优上限；只有严格更小的结果才能替换当前最优。

**并发与提前终止：**

- 候选算法在线程预算内同时运行；总并发受 `threads` 和 `memory_mib` 共同约束。
- 共享上限初始为块的原始大小 `raw_size`。任何候选一旦输出达到或超过当前上限，就不可能胜出。
- 流式编码器通过受限 writer 写向共享上限；为避免 Brotli/LZMA 的逐字节写出导致原子检查开销翻倍，快速路径每 16 KiB 输出检查一次上限，单次大块写出仍立即检查。达到或超过上限即返回取消错误并停止编码。
- 多线程 LZMA2 编码器额外接收同一取消标志，使其活动工作单元一并中止。
- LZ4/Snappy 原始块 API 不支持中途回调，在这类快速候选完成时立即按共享上限淘汰。
- 某个候选完成后若取得更小尺寸，立即更新共享上限，其他已超标候选随即终止；同一过滤器批次中的线程队列也会继续消耗剩余算法并在新上限下快速淘汰。
- 若所有候选都不能严格小于原始大小，则写入未过滤的 Stored 块。

LZMA/LZMA2 使用 `lzma-rust2` 的等级预设作为搜索预算，并覆盖字典、`lc`/`lp`/`pb` 与 BT4/HC4；不额外抬高 fast bytes，避免高等级 BT4 搜索拖慢并发试压。自动选码时 LZMA2 保持单流编码以避免多线程分块字典重置，固定算法模式仍可使用多线程 LZMA2。

### 4.5 自动选块大小

新建页的“自动”（无障碍标签“自动选块大小”）在后台执行两阶段搜索：

1. 选择不超过覆盖总输入所需 2 的幂的候选块大小：1、2、4、8、16、32、64、128、256、512、1024、2048、4096 MiB，并将有效块大小限制在 `solid_data_size_mib` 以内，避免生成彼此等效的候选。
2. 只有一个候选时直接进入完整复核。
3. 候选较多时，先用固定 LZMA2 编码器（筛选等级上限 6）快速生成每个候选的完整 VZ 归档，按最终归档字节数排序；该阶段仍包含真实的 3-bit 算法表、块记录、条目记录与文件头开销，并在线程与内存预算内并行筛选候选块大小。
4. 对快速筛选出的最优候选，使用用户当前自动选码预设、压缩等级和全部设置重新生成完整归档，确认最终字节数、块数与 3-bit 算法表长度。
5. 返回胜出块大小、实际块数、3-bit 算法表字节数以及筛选/复核数量。

因为算法表恒为 `ceil(block_count * 3 / 8)` 字节，块越多算法记录和块索引开销越大；完整归档大小比较同时覆盖压缩收益与这些额外记录成本。两阶段搜索避免把所有块大小都用最慢预设完整重算一遍，同时用固定 LZMA2 代理保留与最终分块行为最接近的排序，并对胜出候选做真实全量复核。

### 4.6 线程与内存

- `threads` 是最大并发工作线程数，同时约束块 worker 与单块内的算法候选线程。
- 多块任务与单块多候选任务统一分配预算；自动选码时单块内的候选并行执行，固定算法且单块时 Zstd/LZMA2 可使用内部多线程编码器。
- `memory_mib` 限制并发 worker 数。每个 worker 的估算包含原始块、当前/最佳候选压缩缓冲、字典工作区与固定 32 MiB 余量，最小并发为 1。
- 实际并行数、自动选码预设及其候选数量显示在 VZ 设置右侧概览中。

## 5. 预处理过滤器

过滤器按固定正向顺序应用：**Delta → BCJ2**；逆变换严格反向：**BCJ2 → Delta**。

### 5.1 Delta

- 距离为 1-256，按 `lzma-rust2` 的 Delta 规则对每个字节做差分。
- 正向完成后输出长度与输入相同，逆变换可完全还原。

### 5.2 BCJ2

- 仅针对 x86 分支转换，使用 `lzma-rust2::filter::bcj2`。
- 编码器输入为一个块，输出 MAIN、CALL、JUMP、RC 四路原始流。
- 过滤结果序列化为：4 个 `u64` 小端分流长度（共 32 字节），随后按 MAIN、CALL、JUMP、RC 顺序拼接各流。
- 该整个过滤结果再交给块算法压缩；解压后按长度切出四路流，用 `Bcj2Reader` 还原并校验四路流全部消费。
- 每个块独立从逻辑位置 0 开始编码，因此块边界不破坏可逆性。

### 5.3 自动检测

- 可执行文件：扩展名（`exe/dll/sys/so/dylib/elf/com/scr/ocx`）或魔数（PE `MZ`、ELF、常见 Mach-O）。
- 音频/视频：扩展名（`wav/mp3/flac/ogg/oga/opus/m4a/aac/wma/mp4/m4v/mkv/mov/avi/webm/mpg/mpeg/ts`）或魔数（RIFF/WAVE、fLaC、OggS、ID3、EBML、`ftyp`、MPEG 同步））。
- `bcj2_auto` 与 `delta_auto` 默认均为开启；当块内任意组成文件命中提示时，将对应过滤器加入候选。只有过滤后压缩结果更小时才会被采用。

## 6. 安全与完整性

读取器在分配大内存或写文件前执行：

- 验证魔数、版本、文件头长度、保留字段、文件头 CRC、索引整体 CRC、索引载荷 CRC。
- 验证 `data_offset = 64`、`index_offset = data_offset + data_length`、`index_offset + index_length == file_len`。
- 限制索引不超过 512 MiB、条目与块各不超过 1,000,000、单块原始大小不超过 8 GiB。
- 验证 `codec_table_len = ceil(block_count * 3 / 8)` 且尾部填充位为 0。
- 验证块逻辑偏移和存储偏移连续、总数匹配、`stored_size <= raw_size`、Stored/过滤器组合合法。
- 验证条目路径安全、大小与偏移范围、文件区间不重叠、文件总大小等于块原始总量。
- 每个块读取后先校验存储 CRC32，解压/逆过滤后再校验原始 CRC32，并检查输出长度精确等于声明值。
- 解压不信任归档中的绝对路径或 `..`；符号链接在创建与解压时均不支持。

## 7. v1 边界

当前 VZ v1 不包含加密、分卷、恢复记录或归档内可编辑。修改时间按 Unix 秒写入索引，解压在文件系统允许时尽力恢复。格式保留版本号与未知位拒绝策略，以便未来在保持 v1 读取兼容的前提下扩展。
