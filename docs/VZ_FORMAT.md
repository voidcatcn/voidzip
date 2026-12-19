# VoidZip VZ v2 格式规范（兼容读取 v1）

VZ 是 VoidZip 的自研本地归档格式。v2 在保持块级独立压缩、逐块 3-bit 算法记录、可选固实分组和可逆预处理过滤器的基础上，加入压缩索引、顺序推导偏移、路径前缀编码、BCJ2 四路分流压缩以及多架构 BCJ 过滤器。读取器同时接受 v1 与 v2；写入器只生成 v2。

本文档描述当前实现，官方参考实现为仓库内的 Rust crate [`crates/voidzip-vz`](../crates/voidzip-vz/README.md)（库名 `voidzip_vz`），VoidZip 应用与 CLI 直接依赖该实现。所有定长整数均为小端序（little-endian），CRC32 使用 IEEE 802.3 多项式（`crc32fast`）。`uvarint` 为无符号 LEB128（最多 10 字节，拒绝溢出）；`svarint` 先做 ZigZag 编码再做 `uvarint`。

## 1. 总体布局

```text
+------------------------------+ 0
| 64 字节文件头                |
+------------------------------+ 64 = data_offset
| 连续数据区（各块压缩后字节） |
+------------------------------+ index_offset
| 索引（头 + 编码载荷）        |
+------------------------------+ 文件末尾
```

文件头 `data_offset` 固定为 64，`index_offset` 必须等于 `data_offset + data_length`，文件末尾必须等于 `index_offset + index_length`，不接受尾随垃圾数据。

## 2. 文件头（64 字节）

| 偏移 | 长度 | 字段 | 说明 |
| ---: | ---: | --- | --- |
| 0 | 8 | `magic` | ASCII `VOIDZIP\0` |
| 8 | 2 | `version` | 写入 `2`；读取同时接受 `1` 与 `2` |
| 10 | 2 | `header_len` | `64` |
| 12 | 4 | `flags` | 见下表 |
| 16 | 8 | `data_offset` | 固定为 `64` |
| 24 | 8 | `data_length` | 数据区总字节数 |
| 32 | 8 | `index_offset` | `data_offset + data_length` |
| 40 | 8 | `index_length` | 索引总字节数；v2 至少 28，v1 至少 20 |
| 48 | 4 | `index_crc32` | 整个索引字节的 CRC32 |
| 52 | 4 | `header_crc32` | 文件头前 52 字节的 CRC32 |
| 56 | 8 | `reserved` | 必须全为 0 |

`flags` 位定义：

| 位 | 含义 |
| ---: | --- |
| 0 | `block_enabled`：启用块切分 |
| 1 | `auto_block_codec`：逐块自动选择预设中的最小结果 |
| 2 | `extension_sort`：创建时按扩展名排序 |
| 3 | `bcj_auto`：可执行文件自动尝试 BCJ/BCJ2 |
| 4 | `delta_auto`：音视频自动尝试 Delta |
| 5 | `bt4`：LZMA/LZMA2 使用 Binary Tree 4-byte 匹配器 |
| 6-7 | `search_preset`：`0` = 全量 8 算法，`1` = TOP2，`2` = TOP4（默认），`3` = 非法 |
| 8-31 | 保留，必须为 0，读取时拒绝未知位 |

文件头 `flags` 必须与索引载荷中的设置一致。

## 3. 索引

### 3.1 v2 索引头（28 字节）

| 偏移 | 长度 | 字段 | 说明 |
| ---: | ---: | --- | --- |
| 0 | 8 | `magic` | ASCII `VZINDEX\0` |
| 8 | 2 | `version` | `2`，必须与文件头版本一致 |
| 10 | 2 | `header_len` | `28` |
| 12 | 4 | `payload_len` | 头部之后编码载荷字节数 |
| 16 | 4 | `payload_crc32` | 编码载荷的 CRC32 |
| 20 | 4 | `raw_payload_len` | 解码后原始索引载荷字节数 |
| 24 | 1 | `encoding` | `0` = 原始载荷，`1` = Zstandard 压缩 |
| 25 | 3 | `reserved` | 必须全为 0 |

索引完整字节的 CRC32 保存在文件头 `index_crc32`。`payload_len`、`raw_payload_len` 与解码后的实际长度都必须精确一致，且均不得超过 512 MiB。若 Zstandard 解码后长度不符或超出限制，必须拒绝归档。写入器按索引大小和内存预算选择 Zstandard 压缩等级，并在压缩后更大时回退到 `encoding=0`；读取器不依赖编码等级。

v1 索引头固定 20 字节：`magic(8)`、`version=1(2)`、`header_len=20(2)`、`payload_len(4)`、`payload_crc32(4)`，随后为未压缩载荷。读取 v1 时不使用 v2 的压缩与紧凑记录规则。

### 3.2 v2 原始索引载荷

解码后的 v2 载荷按顺序包含：

1. 设置（见 3.3）
2. `entry_count: uvarint`
3. `block_count: uvarint`
4. 3-bit 算法表：长度恒为 `ceil(block_count * 3 / 8)`，不单独存长度
5. `block_count` 条 v2 紧凑块记录
6. `entry_count` 条 v2 紧凑条目记录

条目与块数量均不得超过 1,000,000。所有尾部多余字节必须拒绝。

### 3.3 设置（v2）

| 顺序 | 长度 | 字段 |
| ---: | ---: | --- |
| 0 | 1 | `option_flags`：bit0-5 与文件头同义，bit6-7 必须为 0 |
| 1 | 1 | `archive_codec`：打包/Stored 记录算法编码（3-bit 编码表值） |
| 2 | 1 | `compression_level`，0-9 |
| 3-5 | 3 | `lzma_lc`、`lzma_lp`、`lzma_pb`，各 0-4 且 `lc + lp <= 4` |
| 6-8 | 3 | `zstd_window_log`（10-27）、`brotli_lgwin`（10-24）、`ppmd_order`（2-16） |
| 9 | varint | `block_size_mib`，1-4096 |
| 10 | varint | `dictionary_size_mib`，1-1024 |
| 11 | varint | `solid_data_size_mib`，1-4096 |
| 12 | varint | `threads`，1-256 |
| 13 | varint | `memory_mib`，64-65536 |
| 14 | varint | `delta_distance`，1-256 |

`search_preset` 仍由文件头 bits 6-7 保存，不重复写入载荷。v1 设置使用固定 42 字节布局，读取器保留兼容解析。

### 3.4 3-bit 算法表

`block_count` 个算法编码各占 3 bit，按最低位优先（LSB-first）紧密排列，总长度为 `ceil(block_count * 3 / 8)` 字节。跨字节时第一个字节保存低位，剩余高位写入下一个字节；未使用尾部填充位必须为 0。算法编码：`0` Zstd、`1` LZMA、`2` LZMA2、`3` DEFLATE、`4` Brotli、`5` LZ4、`6` Snappy、`7` PPMd。

### 3.5 v2 块记录（紧凑）

| 顺序 | 长度 | 字段 | 说明 |
| ---: | ---: | --- | --- |
| 0 | varint | `raw_size` | 原始字节数，1..8 GiB |
| 1 | varint | `stored_size` | 数据区实际字节数，1..`raw_size` |
| 2 | 4 | `raw_crc32` | 原始块 CRC32 |
| 3 | 4 | `stored_crc32` | 存储块载荷 CRC32 |
| 4 | 1 | `flow_flags` | 见下表 |
| 5 | 1 | `codec_prop` | LZMA 属性字节，其他算法写 0 |
| 6 | varint | `filtered_size` | 仅 v2 合并 BCJ2（`bcj2=1 && bcj2_split=0`）存在，解码后过滤载荷字节数；见下方约束 |
| 7 | varint | `delta_distance` | 仅 `flow_flags.delta=1` 时存在，1-256；否则省略并视为 0 |

`flow_flags`：

| 位 | 含义 |
| ---: | --- |
| 0 | `stored`：原始载荷直接存储 |
| 1 | `bcj2`：x86 BCJ2 预处理 |
| 2 | `delta`：Delta 预处理 |
| 3-5 | `bcj_arch`：`0` 无、`1` ARM、`2` ARM64、`3` ARM Thumb、`4` PowerPC、`5` SPARC、`6` IA-64、`7` RISC-V |
| 6 | 保留，必须为 0 |
| 7 | `bcj2_split`：BCJ2 四路流分别使用块算法压缩；仅 `bcj2=1` 时允许 |

约束：`bcj2` 与 `bcj_arch` 互斥；`stored` 块不得启用任何过滤器；未启用 Delta 时 `delta_distance` 必须为 0；分流 BCJ2 不得携带 `filtered_size`。v2 合并 BCJ2 必带 `filtered_size`，其范围必须满足 `raw_size + 32 <= filtered_size <= min(raw_size * 2 + 4096, 12 GiB + 4096)`。块逻辑偏移与存储偏移不写入记录，读取时分别按累计 `raw_size` 与累计 `stored_size` 推导，并必须连续且与数据区长度一致。

v1 块记录固定 40 字节：`logical_offset:u64`、`raw_size:u64`、`stored_size:u64`、`raw_crc32:u32`、`stored_crc32:u32`、`flags:u8`、`codec_prop:u8`、`delta_distance:u16`、4 字节保留零。v1 仅允许 flags 位 0-2。

### 3.6 v2 条目记录（顺序偏移与路径前缀编码）

v2 条目采用顺序推导偏移。写入器把目录和零字节文件排在前面（按路径排序），再按 `data_offset` 升序、路径次序写入非空文件；读取器按载荷中的记录顺序从 0 开始累计非空文件大小来推导 `data_offset`。因此文件范围自动不重叠、无空洞，且所有非空文件大小之和必须精确等于全部块 `raw_size` 之和。

| 顺序 | 长度 | 字段 | 说明 |
| ---: | ---: | --- | --- |
| 0 | varint | `prefix_len` | 与上一条目路径共享的字节前缀长度 |
| 1 | varint | `suffix_len` | 本条路径后缀字节数 |
| 2 | 1 | `flags` | bit0 = `is_dir`，其余位必须为 0 |
| 3 | varint | `size` | 文件大小；目录必须为 0 |
| 4 | svarint | `modified_unix_secs` | Unix 秒；未知时 -1 |
| 5 | `suffix_len` | `suffix` | UTF-8 路径后缀字节 |

解码时由上一条目的完整路径取前 `prefix_len` 字节，再拼接 `suffix` 得到当前路径；第一条目的上一条路径为空。必须验证 `prefix_len <= previous_path.len()`、拼接长度不溢出且不超过 512 MiB、结果为合法 UTF-8 相对路径。展示层可以按路径重新排序，不需要保留线缆顺序。

v1 条目记录为 `path_len:u32`、`is_dir:u8`、3 字节保留零、`size:u64`、`data_offset:u64`、`modified_unix_secs:i64`，随后为路径字节；v1 读取仍显式校验范围和不重叠。

解码后验证：路径为合法 UTF-8、拒绝绝对路径/反斜杠/空组件/`.`/`..`/冒号；路径唯一；目录大小为零；非空文件总大小等于块原始总大小。Windows 与 macOS 还需拒绝大小写折叠后冲突的路径。

## 4. 数据区与过滤器

数据区按块顺序连续存放 `stored_size` 字节，无分隔符。块内正向过滤顺序固定为 **Delta → BCJ/BCJ2**，逆变换固定为 **BCJ/BCJ2 → Delta**。

### 4.1 BCJ2 合并载荷（v1 或 `bcj2_split=0`）

x86 BCJ2 生成的四个原始分流按 MAIN、CALL、JUMP、RC 顺序拼接。载荷开头是 4 个 `u64` 小端未压缩分流长度（32 字节），随后是四路流原始字节；整个载荷再由块算法压缩。前三路 MAIN+CALL+JUMP 的总长度必须等于块 `raw_size`，RC 流是额外开销。

v2 合并 BCJ2 块的块记录显式保存 `filtered_size`，解压器必须精确输出该长度后再逆过滤。v1 没有该字段；为兼容旧归档，v1 解压器在有界安全上限内解完各算法自然结尾，读取载荷头的四个 `u64` 长度，校验前三路之和等于 `raw_size` 后裁剪解码器尾部填充，再执行 BCJ2 逆变换与 `raw_crc32` 校验。任何超出上限、截断或长度不一致都必须拒绝。

### 4.2 BCJ2 分流载荷（v2，`bcj2_split=1`）

四路 BCJ2 原始流按 MAIN、CALL、JUMP、RC 顺序分别使用块算法压缩，然后由 8 个 `uvarint` 与压缩流拼接成块载荷：

1. 4 个未压缩流长度（`raw_len[0..4]`）
2. 4 个压缩流长度（`packed_len[0..4]`）
3. 4 个压缩流按顺序拼接

未压缩长度为 0 的流必须没有压缩字节。读取时先验证前三路未压缩长度之和等于 `raw_size`、四路原始长度在安全上限内；每个流必须解压到各自声明的精确长度，四个压缩流长度之和必须恰好消耗剩余载荷；随后由 BCJ2 还原原始字节并校验 `raw_size` 与 `raw_crc32`。`stored_crc32` 覆盖整个分流载荷。

自动选码同时把合并 BCJ2 与分流 BCJ2 作为候选，由实际存储字节数决定采用哪一种。

### 4.3 单流架构 BCJ

ARM、ARM64、ARM Thumb、PowerPC、SPARC、IA-64 和 RISC-V 可执行文件使用对应单流 BCJ 过滤器，`bcj_arch` 记录类型。过滤后长度保持不变，再交给块算法压缩。可执行架构检测覆盖 ELF `e_machine`、PE COFF `Machine` 与 Mach-O/fat 头；无法识别的可执行文件回退为 x86 BCJ2 候选。`bcj_auto` 同时控制 BCJ2 与架构 BCJ 候选。

### 4.4 Delta

距离 1-256，使用 `lzma-rust2` 的 Delta 规则对每个字节差分；长度不变。仅当 `delta_auto` 且块提示包含音频/视频时加入候选，可与 BCJ/BCJ2 组合。

### 4.5 自动检测

- 可执行：扩展名 `exe/dll/sys/so/dylib/elf/com/scr/ocx`，或 PE `MZ`、ELF、Mach-O/fat 魔数。
- 音视频：命中常见扩展名，或 `RIFF/WAVE`、`fLaC`、`OggS`、`ID3`、EBML、`ftyp`、MPEG 同步魔数。
- 过滤器只产生候选，只有实际压缩后更小才采用。

## 5. 块规划与压缩选择

### 5.1 扩展名排序与固实分组

- `extension_sort=1` 时，文件按扩展名和路径稳定排序后进入数据流；v2 条目按数据顺序写入并由顺序推导 `data_offset`，展示层按路径重新排序。
- 文件按 `solid_data_size_mib` 聚合为固实组，并在块启用时按 `block_size_mib` 切分。
- 当 `block_size_mib < solid_data_size_mib` 且固实组总大小确实超过块上限时，块规划在扩展名变化处优先封块，但仅当当前块已达到 `max(1, block_size / 8)` 字节时才封块；若整个固实组能放进一个块则保持单块。这样既避免大块内混入明显不同的文件类型，也不会为大量极小的不同扩展名制造过多块或丢失单块上下文。该策略不改变二进制格式。

### 5.2 算法与过滤器搜索

- TOP2 = LZMA2 + Brotli；TOP4（默认）= LZMA2 + Brotli + LZMA + PPMd；全量 = 8 种算法。
- 当前块的所有“候选算法 × 可用过滤器”任务在统一线程/内存预算内并行执行，共享当前最优字节上限；流式编码器达到/超过上限立即取消，多线程 LZMA2 还共享取消标志。
- 无过滤器以外，x86 同时尝试合并 BCJ2 与分流 BCJ2；架构过滤器和 Delta 组合也参与同一体积比较。
- LZMA/LZMA2 使用 `lzma-rust2` 的 BT4/HC4、字典、线程和 lc/lp/pb；Zstd 使用原生 C 库并支持窗口设置；DEFLATE 使用 `zlib-rs`；Brotli、LZ4、Snappy、PPMd 使用 Rust 实现。

### 5.3 自动选块大小

自动搜索按 1、2、4、8、…、4096 MiB（受固实上限限制）并行生成真实 VZ v2 代理归档，再在相邻候选间做整数 MiB 细化；代理体积包含压缩数据、3-bit 算法表、紧凑块/条目记录、压缩后的索引与文件头。细化只有至少再节省 `max(4 KiB, 初始体积 / 1024)` 才替换初始结果，最终创建时按完整预设产生正式归档。

## 6. 读取安全

读取器在分配大内存、解压或写文件前验证：

- 魔数、版本、头长度、保留字段、文件头 CRC、索引整体 CRC、v2 编码载荷 CRC 与 Zstandard 原始长度；
- `data_offset=64`、`index_offset=data_offset+data_length`、文件长度精确匹配索引尾部；
- `raw_payload_len` 与编码载荷长度解析后的索引长度均不超过 512 MiB；
- 条目/块数量上限、varint 溢出、3-bit 填充位、块记录过滤组合和保留位；
- 块原始大小上限 8 GiB，`stored_size <= raw_size`，Stored 块大小严格相等；v2 合并 BCJ2 的 `filtered_size` 必须存在且处于 `raw_size + 32` 到安全上限之间；
- 块逻辑/存储偏移连续、数据区总长度；v2 条目偏移由文件大小推导且总大小精确等于块原始总量；
- 每个块先校验存储 CRC32，再解压/逆过滤并校验原始 CRC32 与精确输出长度；合并 BCJ2 校验前三路长度与 `raw_size`，分流 BCJ2 校验每个子流长度及四路总消耗；
- v2 路径前缀不得越过上一条路径，拼接后仍须是合法 UTF-8 安全路径；平台大小写冲突另行拒绝。

## 7. 兼容与边界

- v2 写入器生成的归档需要支持 v2 的读取器；当前读取器完整支持 v1（含旧版合并 BCJ2 载荷恢复）与 v2。
- v1 和 v2 都不包含加密、分卷或恢复记录；VZ 归档内不可直接编辑。
- 修改时间按 Unix 秒保存，解压时在文件系统允许时尽力恢复。
- 未知版本、未知标志位和未定义过滤器组合一律拒绝，不做静默兼容。
