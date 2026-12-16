//! Public VZ configuration and codec identifiers.

use serde::{Deserialize, Serialize};

pub const MIB: u64 = 1024 * 1024;
pub const MAX_BLOCK_SIZE_MIB: u64 = 4096;
pub const MAX_SOLID_SIZE_MIB: u64 = 4096;
pub const MAX_DICTIONARY_SIZE_MIB: u32 = 1024;
pub const MAX_THREADS: u16 = 256;
pub const MIN_MEMORY_MIB: u32 = 64;
pub const MAX_MEMORY_MIB: u32 = 65_536;

pub const BLOCK_SIZE_PRESETS: &[u64] = &[1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096];
pub const DICTIONARY_SIZE_PRESETS: &[u32] = &[1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024];
pub const SOLID_SIZE_PRESETS: &[u64] = &[1, 4, 16, 64, 128, 256, 512, 1024, 2048, 4096];
pub const THREAD_PRESETS: &[u16] = &[1, 2, 4, 6, 8, 12, 16, 24, 32, 64, 128, 256];
pub const MEMORY_PRESETS: &[u32] = &[
    64, 128, 256, 512, 1024, 2048, 4096, 8192, 16_384, 32_768, 65_536,
];
pub const DELTA_DISTANCE_PRESETS: &[u16] = &[1, 2, 4, 8, 16, 32, 64, 128, 256];
pub const ZSTD_WINDOW_LOG_PRESETS: &[u8] = &[10, 12, 14, 16, 18, 20, 22, 24, 26, 27];
pub const BROTLI_LGWIN_PRESETS: &[u8] = &[10, 12, 14, 16, 18, 20, 22, 24];

/// The eight block codecs encoded by the VZ 3-bit code table.
///
/// Stored blocks use a separate block flag and therefore do not consume a
/// ninth codec code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ArchiveCodec {
    #[default]
    Zstd = 0,
    Lzma = 1,
    Lzma2 = 2,
    Deflate = 3,
    Brotli = 4,
    Lz4 = 5,
    Snappy = 6,
    Ppmd = 7,
}

impl ArchiveCodec {
    pub const ALL: [Self; 8] = [
        Self::Zstd,
        Self::Lzma,
        Self::Lzma2,
        Self::Deflate,
        Self::Brotli,
        Self::Lz4,
        Self::Snappy,
        Self::Ppmd,
    ];

    pub const fn code(self) -> u8 {
        self as u8
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Zstd),
            1 => Some(Self::Lzma),
            2 => Some(Self::Lzma2),
            3 => Some(Self::Deflate),
            4 => Some(Self::Brotli),
            5 => Some(Self::Lz4),
            6 => Some(Self::Snappy),
            7 => Some(Self::Ppmd),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Zstd => "Zstd",
            Self::Lzma => "LZMA",
            Self::Lzma2 => "LZMA2",
            Self::Deflate => "DEFLATE",
            Self::Brotli => "Brotli",
            Self::Lz4 => "LZ4",
            Self::Snappy => "Snappy",
            Self::Ppmd => "PPMd",
        }
    }

    pub const fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    pub const fn previous(self) -> Self {
        Self::ALL[(self as usize + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Candidate presets for per-block automatic codec selection.
///
/// All presets run candidates concurrently. The default `Top4` balances the
/// strongest ratio codecs with early cancellation; `Full` is meant for
/// exhaustive comparison/testing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum VzSearchPreset {
    Top2,
    #[default]
    Top4,
    Full,
}

static TOP2_CODECS: [ArchiveCodec; 2] = [ArchiveCodec::Lzma2, ArchiveCodec::Brotli];
static TOP4_CODECS: [ArchiveCodec; 4] = [
    ArchiveCodec::Lzma2,
    ArchiveCodec::Brotli,
    ArchiveCodec::Lzma,
    ArchiveCodec::Ppmd,
];
static FULL_CODECS: [ArchiveCodec; 8] = [
    ArchiveCodec::Lzma2,
    ArchiveCodec::Brotli,
    ArchiveCodec::Lzma,
    ArchiveCodec::Ppmd,
    ArchiveCodec::Zstd,
    ArchiveCodec::Deflate,
    ArchiveCodec::Lz4,
    ArchiveCodec::Snappy,
];

impl VzSearchPreset {
    /// Codec candidates in evaluation order, strongest-ratio algorithms first.
    pub fn codecs(self) -> &'static [ArchiveCodec] {
        match self {
            Self::Top2 => &TOP2_CODECS,
            Self::Top4 => &TOP4_CODECS,
            Self::Full => &FULL_CODECS,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Top2 => "TOP2",
            Self::Top4 => "TOP4",
            Self::Full => "全量",
        }
    }

    pub const fn summary(self) -> &'static str {
        match self {
            Self::Top2 => "LZMA2 + Brotli",
            Self::Top4 => "LZMA2 + Brotli + LZMA + PPMd",
            Self::Full => "全部 8 种算法",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Top2 => Self::Top4,
            Self::Top4 => Self::Full,
            Self::Full => Self::Top2,
        }
    }

    pub const fn previous(self) -> Self {
        match self {
            Self::Top2 => Self::Full,
            Self::Top4 => Self::Top2,
            Self::Full => Self::Top4,
        }
    }

    /// VZ v1 header bits 6-7. Code 0 is `Full` so legacy archives keep their
    /// original all-algorithms behavior.
    pub const fn header_code(self) -> u8 {
        match self {
            Self::Full => 0,
            Self::Top2 => 1,
            Self::Top4 => 2,
        }
    }

    pub const fn from_header_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Full),
            1 => Some(Self::Top2),
            2 => Some(Self::Top4),
            _ => None,
        }
    }
}
/// VZ compression and container settings.
///
/// `block_enabled` enables per-block codec selection. When it is disabled,
/// each solid group is compressed as one stream with `archive_codec` (Zstd by
/// default). `auto_block_codec` lets each block choose the smallest codec from
/// the selected [`VzSearchPreset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VzOptions {
    pub block_enabled: bool,
    pub block_size_mib: u64,
    pub auto_block_codec: bool,
    pub search_preset: VzSearchPreset,
    pub archive_codec: ArchiveCodec,
    pub compression_level: u8,
    pub dictionary_size_mib: u32,
    pub solid_data_size_mib: u64,
    pub threads: u16,
    pub memory_mib: u32,
    pub lzma_lc: u8,
    pub lzma_lp: u8,
    pub lzma_pb: u8,
    pub zstd_window_log: u8,
    pub brotli_lgwin: u8,
    pub ppmd_order: u8,
    pub delta_distance: u16,
    pub bcj2_auto: bool,
    pub extension_sort: bool,
    pub bt4: bool,
    pub delta_auto: bool,
}

impl Default for VzOptions {
    fn default() -> Self {
        let threads = std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(4)
            .clamp(1, usize::from(MAX_THREADS)) as u16;
        Self {
            block_enabled: true,
            block_size_mib: 4,
            auto_block_codec: true,
            search_preset: VzSearchPreset::Top4,
            archive_codec: ArchiveCodec::Zstd,
            compression_level: 6,
            dictionary_size_mib: 16,
            solid_data_size_mib: 64,
            threads,
            memory_mib: 1024,
            lzma_lc: 3,
            lzma_lp: 0,
            lzma_pb: 2,
            zstd_window_log: 24,
            brotli_lgwin: 22,
            ppmd_order: 8,
            delta_distance: 4,
            bcj2_auto: true,
            extension_sort: true,
            bt4: true,
            delta_auto: true,
        }
    }
}

impl VzOptions {
    /// Clamp settings that came from user interaction or an older config file.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.block_size_mib = self.block_size_mib.clamp(1, MAX_BLOCK_SIZE_MIB);
        self.compression_level = self.compression_level.min(9);
        self.dictionary_size_mib = self.dictionary_size_mib.clamp(1, MAX_DICTIONARY_SIZE_MIB);
        self.solid_data_size_mib = self.solid_data_size_mib.clamp(1, MAX_SOLID_SIZE_MIB);
        self.threads = self.threads.clamp(1, MAX_THREADS);
        self.memory_mib = self.memory_mib.clamp(MIN_MEMORY_MIB, MAX_MEMORY_MIB);
        self.lzma_lc = self.lzma_lc.min(4);
        self.lzma_lp = self.lzma_lp.min(4);
        self.lzma_pb = self.lzma_pb.min(4);
        if self.lzma_lc + self.lzma_lp > 4 {
            self.lzma_lp = 4 - self.lzma_lc;
        }
        self.zstd_window_log = self.zstd_window_log.clamp(10, 27);
        self.brotli_lgwin = self.brotli_lgwin.clamp(10, 24);
        self.ppmd_order = self.ppmd_order.clamp(2, 16);
        self.delta_distance = self.delta_distance.clamp(1, 256);
        self
    }

    /// Validate settings read from an untrusted VZ index.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_BLOCK_SIZE_MIB).contains(&self.block_size_mib) {
            return Err("VZ 块大小超出允许范围".into());
        }
        if self.compression_level > 9 {
            return Err("VZ 压缩等级必须位于 0-9".into());
        }
        if !(1..=MAX_DICTIONARY_SIZE_MIB).contains(&self.dictionary_size_mib) {
            return Err("VZ 字典大小超出允许范围".into());
        }
        if !(1..=MAX_SOLID_SIZE_MIB).contains(&self.solid_data_size_mib) {
            return Err("VZ 固实数据大小超出允许范围".into());
        }
        if !(1..=MAX_THREADS).contains(&self.threads) {
            return Err("VZ 线程数超出允许范围".into());
        }
        if !(MIN_MEMORY_MIB..=MAX_MEMORY_MIB).contains(&self.memory_mib) {
            return Err("VZ 内存预算超出允许范围".into());
        }
        if self.lzma_lc > 4 || self.lzma_lp > 4 || self.lzma_pb > 4 {
            return Err("VZ LZMA lc/lp/pb 参数无效".into());
        }
        if self.lzma_lc + self.lzma_lp > 4 {
            return Err("VZ LZMA lc + lp 不能大于 4".into());
        }
        if !(10..=27).contains(&self.zstd_window_log) {
            return Err("VZ Zstd 窗口对数超出允许范围".into());
        }
        if !(10..=24).contains(&self.brotli_lgwin) {
            return Err("VZ Brotli 窗口对数超出允许范围".into());
        }
        if !(2..=16).contains(&self.ppmd_order) {
            return Err("VZ PPMd 阶数超出允许范围".into());
        }
        if !(1..=256).contains(&self.delta_distance) {
            return Err("VZ Delta 距离超出允许范围".into());
        }
        Ok(())
    }

    pub const fn block_size_bytes(self) -> u64 {
        self.block_size_mib.saturating_mul(MIB)
    }

    pub const fn solid_size_bytes(self) -> u64 {
        self.solid_data_size_mib.saturating_mul(MIB)
    }

    pub const fn dictionary_size_bytes(self) -> u32 {
        (self.dictionary_size_mib as u64 * MIB) as u32
    }

    pub const fn effective_auto_block_codec(self) -> bool {
        self.block_enabled && self.auto_block_codec
    }

    /// Estimate how many total compression workers fit in the configured
    /// memory and thread budgets. The same limit caps concurrent blocks and
    /// concurrent codec candidates inside a block.
    pub fn effective_workers(self, block_bytes: u64) -> usize {
        let dictionary = u64::from(self.dictionary_size_bytes());
        let worker_bytes = block_bytes
            .saturating_mul(3)
            .saturating_add(dictionary.saturating_mul(8))
            .saturating_add(32 * MIB)
            .max(64 * MIB);
        let by_memory = (u64::from(self.memory_mib) * MIB / worker_bytes).max(1);
        usize::try_from(by_memory)
            .unwrap_or(usize::MAX)
            .min(usize::from(self.threads))
            .max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_prefer_zstd_and_auto_blocks() {
        let options = VzOptions::default();
        assert_eq!(options.archive_codec, ArchiveCodec::Zstd);
        assert!(options.block_enabled);
        assert!(options.auto_block_codec);
        assert_eq!(options.search_preset, VzSearchPreset::Top4);
        assert!(options.bt4);
        assert!(options.extension_sort);
        assert!(options.bcj2_auto);
        assert!(options.delta_auto);
    }

    #[test]
    fn memory_budget_caps_worker_concurrency() {
        let constrained = VzOptions {
            threads: 16,
            memory_mib: 64,
            dictionary_size_mib: 16,
            block_size_mib: 4,
            ..VzOptions::default()
        };
        assert_eq!(constrained.effective_workers(4 * MIB), 1);

        let roomy = VzOptions {
            threads: 8,
            memory_mib: 4096,
            dictionary_size_mib: 4,
            block_size_mib: 4,
            ..VzOptions::default()
        };
        assert!(roomy.effective_workers(4 * MIB) > 1);
    }
    #[test]
    fn search_presets_cover_top2_top4_and_full_candidates() {
        assert_eq!(
            VzSearchPreset::Top2.codecs(),
            &[ArchiveCodec::Lzma2, ArchiveCodec::Brotli]
        );
        assert_eq!(VzSearchPreset::Top4.codecs().len(), 4);
        assert!(VzSearchPreset::Top4.codecs().contains(&ArchiveCodec::Lzma2));
        assert!(
            VzSearchPreset::Top4
                .codecs()
                .contains(&ArchiveCodec::Brotli)
        );
        assert!(VzSearchPreset::Top4.codecs().contains(&ArchiveCodec::Lzma));
        assert!(VzSearchPreset::Top4.codecs().contains(&ArchiveCodec::Ppmd));
        assert_eq!(VzSearchPreset::Full.codecs().len(), 8);
        for codec in ArchiveCodec::ALL {
            assert!(VzSearchPreset::Full.codecs().contains(&codec));
        }
        for preset in [
            VzSearchPreset::Top2,
            VzSearchPreset::Top4,
            VzSearchPreset::Full,
        ] {
            assert_eq!(
                VzSearchPreset::from_header_code(preset.header_code()),
                Some(preset)
            );
        }
        assert_eq!(VzSearchPreset::Top4.next(), VzSearchPreset::Full);
        assert_eq!(VzSearchPreset::Top2.previous(), VzSearchPreset::Full);
        assert!(VzSearchPreset::from_header_code(3).is_none());
    }

    #[test]
    fn normalization_keeps_lzma_context_bits_compatible() {
        let options = VzOptions {
            lzma_lc: 9,
            lzma_lp: 8,
            block_size_mib: 0,
            threads: 0,
            ..VzOptions::default()
        }
        .normalized();
        assert_eq!(options.lzma_lc, 4);
        assert_eq!(options.lzma_lp, 0);
        assert_eq!(options.block_size_mib, 1);
        assert_eq!(options.threads, 1);
        assert!(options.validate().is_ok());
    }
}
