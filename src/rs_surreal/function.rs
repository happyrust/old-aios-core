use crate::SUL_DB;
use crate::rs_surreal::model_storage::{STORAGE_VERSION_RECORD, STORAGE_VERSION_TABLE};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use surrealdb::Connection;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

/// 已退役的旧版 SurrealQL 架构元信息表（仅用于迁移期读取与 `REMOVE TABLE IF EXISTS` 清理）。
const LEGACY_SCHEMA_META_TABLE: &str = "surreal_schema_meta";
/// 已退役的旧版 SurrealQL 架构变更日志表（仅用于迁移期读取与 `REMOVE TABLE IF EXISTS` 清理）。
const LEGACY_SCHEMA_CHANGELOG_TABLE: &str = "surreal_schema_changelog";
/// 当前数据库 SurrealQL 架构版本号（单调递增）。
pub const CURRENT_SCHEMA_VERSION: u32 = 6;

/// 单条架构版本变更记录（编译期权威声明，初始化时写入 `storage_version:current.changelog`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SchemaChangelogEntry {
    pub version: u32,
    pub date: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
    pub breaking: bool,
}

/// 架构版本变更历史，按 `version` 严格递增；末项版本号必须等于 [`CURRENT_SCHEMA_VERSION`]。
pub const SCHEMA_CHANGELOG: &[SchemaChangelogEntry] = &[
    SchemaChangelogEntry {
        version: 1,
        date: "2026-08-07",
        title: "inst_relate 祖先打包函数与 pe 复合索引",
        summary: "引入 fn::refno_u64、fn::anc_u64、fn::site_u64、fn::zone_u64 与 pe_dbnum_noun 索引，支持平表化层级定位与快速按库计数。",
        breaking: false,
    },
    SchemaChangelogEntry {
        version: 2,
        date: "2026-10-30",
        title: "房间归属确定性最强边与面板标高排序",
        summary: "新增 fn::room_relate_of、fn::room_num_of、fn::room_panels_of、fn::room_vote_codes 及 room_panel_anchor 回退，消除跨房存储序抖动并显式区分 hd/hh 房间码口径。",
        breaking: false,
    },
    SchemaChangelogEntry {
        version: 3,
        date: "2026-12-04",
        title: "tree_idx 层级索引函数集与统一架构版本台账",
        summary: "引入 tree_idx / tree_idx_state / tree_idx_target、O(1) 单库就绪判断 fn::tree_idx_db_ready、fn::ancestors 与 fn::subtree；fn::ancestor 退为历史版本与兜底备用方案；全部 SurrealQL 脚本与初始化校验统一收口到 aios_core 并记录数据库架构版本号与变更日志。",
        breaking: false,
    },
    SchemaChangelogEntry {
        version: 4,
        date: "2026-12-04",
        title: "多跳 SurrealQL 函数全面切换 tree_idx 与下推过滤",
        summary: "新增 fn::ancestors_with_world 与 fn::subtree_depth；fn::subtree 与 fn::find_deep_children_type(s) 改为经 tree_idx_target 直查键并把 noun 过滤下推至区间扫描；fn::tree_idx_ready / fn::tree_idx_db_ready 兼容 applied_sesno ?? sesno；fn::room_code（hd/hh）与 fn::room_height / fn::room_top_height 2~3 跳遍历接入 tree_idx。",
        breaking: false,
    },
    SchemaChangelogEntry {
        version: 5,
        date: "2026-12-04",
        title: "统一数据库版本台账至 storage_version:current 单表内嵌结构",
        summary: "将 surreal_schema_meta、surreal_schema_changelog 与 storage_version 融合为单表 storage_version:current；存储形状字段（version/shape/rebuild）与 SurrealQL 架构字段（schema_version/room_variant/scripts/scripts_sha256/changelog）分区共存并互不覆盖，退役旧表 surreal_schema_meta 与 surreal_schema_changelog。",
        breaking: false,
    },
    SchemaChangelogEntry {
        version: 6,
        date: "2026-12-16",
        title: "适配官方 SurrealDB 4.0.2 的查询和层级函数",
        summary: "补全空库表声明，更新记录键、数组范围、浮点文本与切片语义，使用 fn::subtree_from_owner 逐层读取无索引子树。4.x 仅使用独立数据目录。",
        breaking: true,
    },
];

/// hd 版 `fn::room_code`（读 `fn::room_relate_of` 的排序边语义，ADR-010 §5）。
const HD_ROOM_CODE: &str = include_str!("../../resource/surreal/fn_query_room_code.surql");
/// hh 版 `fn::room_code`。
const HH_ROOM_CODE: &str = include_str!("../../resource/surreal/fn_query_room_code_hh.surql");

/// `aios_core/resource/surreal/` 的编译期权威快照，按文件名升序排列。
pub const EMBEDDED_SURQL: &[(&str, &str)] = &[
    (
        "common.surql",
        include_str!("../../resource/surreal/common.surql"),
    ),
    ("fn_query_room_code.surql", HD_ROOM_CODE),
    ("fn_query_room_code_hh.surql", HH_ROOM_CODE),
    (
        "fn_query_room_height.surql",
        include_str!("../../resource/surreal/fn_query_room_height.surql"),
    ),
    (
        "get_room_nodes.surql",
        include_str!("../../resource/surreal/get_room_nodes.surql"),
    ),
    (
        "gy_common.surql",
        include_str!("../../resource/surreal/gy_common.surql"),
    ),
    (
        "init_status.surql",
        include_str!("../../resource/surreal/init_status.surql"),
    ),
    (
        "material_common.surql",
        include_str!("../../resource/surreal/material_common.surql"),
    ),
];

/// 按文件名取编译期内置 SurrealQL 脚本原文（例如 `"common.surql"`、`"gy_common.surql"`）。
pub fn embedded_script(name: &str) -> Option<&'static str> {
    EMBEDDED_SURQL
        .iter()
        .find_map(|(script_name, content)| (*script_name == name).then_some(*content))
}

/// 初始化校验必须存在的函数名清单（对应 `INFO FOR DB` 的 `functions` 键，不含 `fn::` 前缀）。
pub const REQUIRED_FUNCTIONS: &[&str] = &[
    "refno_u64",
    "anc_u64",
    "site_u64",
    "zone_u64",
    "ancestor",
    "ancestors",
    "ancestors_with_world",
    "ancestor_path",
    "tree_path",
    "tree_idx_db_ready",
    "tree_idx_ready",
    "subtree",
    "subtree_from_owner",
    "subtree_depth",
    "find_ancestor_type",
    "find_ancestor_types",
    "find_deep_children_type",
    "find_deep_children_types",
    "default_full_name",
    "room_relate_of",
    "room_num_of",
    "room_code",
    "room_panels_of",
    "room_height",
    "room_top_height",
    "plain_float",
    "e3d_dehash",
];

/// 初始化校验必须存在的表名清单（对应 `INFO FOR DB` 的 `tables` 键）。
pub const REQUIRED_TABLES: &[&str] = &[
    "tree_idx",
    "tree_idx_state",
    STORAGE_VERSION_TABLE,
];

/// 房间码函数的项目口径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoomCodeVariant {
    Hd,
    Hh,
}

impl RoomCodeVariant {
    /// 按当前编译期 feature 选择默认口径：`project_hd` 开启时为 `Hd`，否则为 `Hh`。
    pub const fn default_for_build() -> Self {
        #[cfg(feature = "project_hd")]
        {
            Self::Hd
        }
        #[cfg(not(feature = "project_hd"))]
        {
            Self::Hh
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hd => "hd",
            Self::Hh => "hh",
        }
    }
}

/// 统一 SurrealQL 初始化选项。
#[derive(Debug, Clone)]
pub struct SchemaInitOptions {
    /// 生效的 `fn::room_code` 项目口径。
    pub room_variant: RoomCodeVariant,
    /// 可选的站点扩展磁盘脚本目录（例如 `resource/surreal`）。
    /// 若存在则先于内置权威脚本加载；目录不存在时静默跳过，不报错。
    pub disk_extras_dir: Option<PathBuf>,
    /// 是否允许低版本二进制覆盖库中更高版本的架构元信息。默认 `false`（拒绝静默降级）。
    pub allow_downgrade: bool,
    /// 兼容未开启 `project_hd` 的外部进程（如 `rs-server`）：当库内已登记 `room_variant`
    /// 或磁盘扩展目录带有 `zz_room_code_active.surql` 时，保留既有口径而不覆盖为默认口径。
    pub preserve_existing_variant: bool,
}

impl Default for SchemaInitOptions {
    fn default() -> Self {
        Self {
            room_variant: RoomCodeVariant::default_for_build(),
            disk_extras_dir: Some(PathBuf::from("resource/surreal")),
            allow_downgrade: false,
            preserve_existing_variant: false,
        }
    }
}

impl SchemaInitOptions {
    /// 纯内置模式（不读取磁盘扩展目录），适合测试与隔离内存库。
    pub fn embedded_only(room_variant: RoomCodeVariant) -> Self {
        Self {
            room_variant,
            disk_extras_dir: None,
            allow_downgrade: false,
            preserve_existing_variant: false,
        }
    }
}

/// 存在数据库 `storage_version:current` 中的当前 SurrealQL 架构元信息（兼容读取旧 `surreal_schema_meta:current`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaMetaRecord {
    pub version: u32,
    #[serde(default)]
    pub room_variant: String,
    #[serde(default)]
    pub scripts: Vec<String>,
    #[serde(default)]
    pub scripts_sha256: String,
    #[serde(default)]
    pub applied_by: String,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub changelog: Vec<StoredSchemaChangelog>,
}

/// 存在数据库 `storage_version:current.changelog` 中的单条版本变更记录（兼容旧 `surreal_schema_changelog:<version>`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSchemaChangelog {
    pub version: u32,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub breaking: bool,
    #[serde(default)]
    pub applied_at: Option<String>,
}

crate::impl_surreal_value_via_serde!(SchemaMetaRecord, StoredSchemaChangelog);

/// 数据库架构初始化检查状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaCheckStatus {
    /// 架构版本、脚本指纹、房间口径、必需函数/表与探针全部一致。
    Ready,
    /// 库中尚未写入 `storage_version:current.schema_version`（且无旧版 `surreal_schema_meta:current`）。
    Uninitialized,
    /// 库中架构版本低于当前代码要求版本。
    Outdated,
    /// 版本号一致，但脚本指纹、房间口径、必需函数/表、变更日志或探针存在漂移。
    Drifted,
    /// 库中架构版本高于当前二进制支持版本。
    NewerThanCode,
}

/// 数据库架构初始化检查报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SchemaCheckReport {
    pub status: SchemaCheckStatus,
    pub expected_version: u32,
    pub expected_variant: RoomCodeVariant,
    pub expected_sha256: String,
    pub db_meta: Option<SchemaMetaRecord>,
    pub changelog_versions: Vec<u32>,
    pub missing_changelog_versions: Vec<u32>,
    pub missing_functions: Vec<String>,
    pub missing_tables: Vec<String>,
    pub probe_error: Option<String>,
}

impl SchemaCheckReport {
    pub fn is_ready(&self) -> bool {
        self.status == SchemaCheckStatus::Ready
    }

    /// 生成面向启动日志与报错的人类可读摘要。
    pub fn summary(&self) -> String {
        let db_ver = self
            .db_meta
            .as_ref()
            .map(|m| format!("v{}({})", m.version, m.room_variant))
            .unwrap_or_else(|| "none".to_owned());
        format!(
            "status={:?} db={} expected=v{}({}) missing_fn={} missing_tb={} missing_cl={} probe_err={}",
            self.status,
            db_ver,
            self.expected_version,
            self.expected_variant.as_str(),
            self.missing_functions.len(),
            self.missing_tables.len(),
            self.missing_changelog_versions.len(),
            self.probe_error.as_deref().unwrap_or("none"),
        )
    }
}

const REFNO_U64_DEFINE: &str = r#"
DEFINE FUNCTION OVERWRITE fn::refno_u64($r: record) {
    LET $raw = record::id($r);
    LET $id = if type::is_array($raw) { <string> array::at($raw, 0) } else { <string> $raw };
    LET $parts = string::split($id, '_');
    RETURN <int> $parts[0] * 4294967296 + <int> $parts[1];
};
"#;

const ANC_U64_DEFINE: &str = r#"
DEFINE FUNCTION OVERWRITE fn::anc_u64($r: record) {
    LET $chain = if $r.id == none { [] } else {
        array::complement(
            (SELECT VALUE [id,
                owner,
                owner.owner,
                owner.owner.owner,
                owner.owner.owner.owner,
                owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner]
             FROM ONLY $r LIMIT 1),
            [NONE, pe:0_0]
        )
    };
    RETURN array::map($chain, |$a| fn::refno_u64($a));
};
"#;

fn escape_surql_str(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('\'', "\\'")
}

/// 纯 Rust 标准 FIPS-180-4 SHA-256，避免给 `aios_core` 新增外部依赖。
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.chunks_exact(64) {
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// 计算当前内置脚本集 + 架构版本 + 房间口径的确定性 SHA-256 指纹。
pub fn embedded_scripts_sha256(variant: RoomCodeVariant) -> String {
    let mut buf = Vec::new();
    buf.extend_from_slice(format!("schema_v={CURRENT_SCHEMA_VERSION}\n").as_bytes());
    buf.extend_from_slice(format!("room_variant={}\n", variant.as_str()).as_bytes());
    for (name, content) in EMBEDDED_SURQL {
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        // 归一 CRLF -> LF，保证 Windows / Linux 构建指纹完全一致。
        for byte in content.as_bytes() {
            if *byte != b'\r' {
                buf.push(*byte);
            }
        }
        buf.push(0);
    }
    sha256_hex(&buf)
}

async fn read_legacy_changelog_on<C: Connection>(
    db: &Surreal<C>,
) -> anyhow::Result<Vec<StoredSchemaChangelog>> {
    let sql = format!(
        "SELECT version, date, title, summary, breaking, \
         IF applied_at = NONE THEN NONE ELSE type::string(applied_at) END AS applied_at \
         FROM {LEGACY_SCHEMA_CHANGELOG_TABLE} ORDER BY version ASC;"
    );
    let mut response = match db
        .query(sql)
        .await
        .context("读取旧版 surreal_schema_changelog 失败（未送达）")?
        .check()
    {
        Ok(resp) => resp,
        Err(err) if crate::rs_surreal::is_missing_table_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(err).context("读取旧版 surreal_schema_changelog 语句失败"),
    };
    response
        .take(0)
        .context("解码旧版 surreal_schema_changelog 失败")
}

/// 读取库中当前的 SurrealQL 架构元信息（优先 `storage_version:current`，兼容旧版 `surreal_schema_meta:current`）。
pub async fn read_schema_meta_on<C: Connection>(
    db: &Surreal<C>,
) -> anyhow::Result<Option<SchemaMetaRecord>> {
    let unified_sql = format!(
        "SELECT schema_version AS version, room_variant, scripts, scripts_sha256, applied_by, \
         IF schema_updated_at = NONE THEN NONE ELSE type::string(schema_updated_at) END AS updated_at, \
         changelog ?? [] AS changelog \
         FROM {STORAGE_VERSION_RECORD} \
         WHERE schema_version != NONE;"
    );
    match db
        .query(unified_sql)
        .await
        .context("读取 storage_version:current 架构元信息失败（未送达）")?
        .check()
    {
        Ok(mut unified_resp) => {
            let unified_rows: Vec<SchemaMetaRecord> = unified_resp
                .take(0)
                .context("解码 storage_version:current 架构元信息失败")?;
            if let Some(mut meta) = unified_rows.into_iter().next() {
                meta.changelog.sort_by_key(|entry| entry.version);
                return Ok(Some(meta));
            }
        }
        Err(err) if crate::rs_surreal::is_missing_table_error(&err) => {}
        Err(err) => return Err(err).context("读取 storage_version:current 架构元信息语句失败"),
    }

    let legacy_sql = format!(
        "SELECT version, room_variant, scripts, scripts_sha256, applied_by, \
         IF updated_at = NONE THEN NONE ELSE type::string(updated_at) END AS updated_at \
         FROM {LEGACY_SCHEMA_META_TABLE}:current;"
    );
    match db
        .query(legacy_sql)
        .await
        .context("读取旧版 surreal_schema_meta:current 失败（未送达）")?
        .check()
    {
        Ok(mut legacy_resp) => {
            let legacy_rows: Vec<SchemaMetaRecord> = legacy_resp
                .take(0)
                .context("解码旧版 surreal_schema_meta:current 失败")?;
            if let Some(mut meta) = legacy_rows.into_iter().next() {
                meta.changelog = read_legacy_changelog_on(db).await?;
                meta.changelog.sort_by_key(|entry| entry.version);
                return Ok(Some(meta));
            }
        }
        Err(err) if crate::rs_surreal::is_missing_table_error(&err) => {}
        Err(err) => return Err(err).context("读取旧版 surreal_schema_meta:current 语句失败"),
    }
    Ok(None)
}

/// 读取库中保存的全部架构版本变更日志，按版本号升序返回（优先读内嵌 `storage_version:current.changelog`，兼容旧表）。
pub async fn read_schema_changelog_on<C: Connection>(
    db: &Surreal<C>,
) -> anyhow::Result<Vec<StoredSchemaChangelog>> {
    #[derive(Serialize, Deserialize)]
    struct ChangelogHolder {
        #[serde(default)]
        changelog: Option<Vec<StoredSchemaChangelog>>,
    }
    crate::impl_surreal_value_via_serde!(ChangelogHolder);

    let sql = format!("SELECT changelog ?? [] AS changelog FROM ONLY {STORAGE_VERSION_RECORD};");
    match db
        .query(sql)
        .await
        .context("读取 storage_version:current.changelog 失败（未送达）")?
        .check()
    {
        Ok(mut response) => {
            let holder: Option<ChangelogHolder> = response
                .take(0)
                .context("解码 storage_version:current.changelog 失败")?;
            if let Some(mut rows) = holder.and_then(|h| h.changelog)
                && !rows.is_empty()
            {
                rows.sort_by_key(|entry| entry.version);
                return Ok(rows);
            }
        }
        Err(err) if crate::rs_surreal::is_missing_table_error(&err) => {}
        Err(err) => return Err(err).context("读取 storage_version:current.changelog 语句失败"),
    }

    let mut legacy = read_legacy_changelog_on(db).await?;
    legacy.sort_by_key(|entry| entry.version);
    Ok(legacy)
}

/// 进程主库版 [`read_schema_changelog_on`]。
pub async fn read_schema_changelog() -> anyhow::Result<Vec<StoredSchemaChangelog>> {
    read_schema_changelog_on(&SUL_DB).await
}

fn build_changelog_rows(existing: &[StoredSchemaChangelog]) -> Vec<StoredSchemaChangelog> {
    let mut prior_applied_at: BTreeMap<u32, String> = BTreeMap::new();
    for entry in existing {
        if let Some(ts) = entry.applied_at.as_ref().filter(|s| !s.is_empty()) {
            prior_applied_at.insert(entry.version, ts.clone());
        }
    }
    let now = chrono::Utc::now().to_rfc3339();
    SCHEMA_CHANGELOG
        .iter()
        .map(|entry| StoredSchemaChangelog {
            version: entry.version,
            date: entry.date.to_owned(),
            title: entry.title.to_owned(),
            summary: entry.summary.to_owned(),
            breaking: entry.breaking,
            applied_at: Some(
                prior_applied_at
                    .get(&entry.version)
                    .cloned()
                    .unwrap_or_else(|| now.clone()),
            ),
        })
        .collect()
}

async fn load_disk_extras_on<C: Connection>(
    db: &Surreal<C>,
    dir: &std::path::Path,
) -> anyhow::Result<usize> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut files = std::fs::read_dir(dir)
        .with_context(|| format!("读取扩展 SurrealQL 目录 {} 失败", dir.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("surql"))
        })
        .collect::<Vec<PathBuf>>();
    files.sort();
    for path in &files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("<unknown>");
        let mut file = std::fs::File::open(path)
            .with_context(|| format!("打开扩展 SurrealQL 文件 {} 失败", path.display()))?;
        let mut content = String::new();
        file.read_to_string(&mut content)
            .with_context(|| format!("读取扩展 SurrealQL 文件 {} 失败", path.display()))?;
        db.query(content)
            .await
            .with_context(|| format!("加载磁盘扩展脚本 {name} 失败（未送达）"))?;
    }
    Ok(files.len())
}

/// 统一 SurrealQL 初始化入口（显式连接句柄版）。
///
/// 执行顺序：
/// 1. 降级保护：若库内当前架构版本高于 `CURRENT_SCHEMA_VERSION` 且未开启
///    `allow_downgrade`，直接拒绝覆盖。
/// 2. 可选站点扩展脚本：若 `opts.disk_extras_dir` 存在，按文件名升序加载 `.surql` 文件；缺失不报错。
/// 3. 权威内置脚本：按固定顺序灌入 [`EMBEDDED_SURQL`]，并根据 `opts.room_variant` 确保 `fn::room_code` 口径正确。
/// 4. 通过 `UPSERT storage_version:current SET ...` 写入 SurrealQL 架构字段与内嵌 `changelog`
///    （不触碰存储形状字段 `version` / `shape` / `rebuild`），并清理退役旧表。
/// 5. 执行 [`check_surreal_schema_on`] 初始化检查；不通过时直接报错。
pub async fn init_surreal_schema_on<C: Connection>(
    db: &Surreal<C>,
    opts: &SchemaInitOptions,
) -> anyhow::Result<SchemaCheckReport> {
    let existing = read_schema_meta_on(db).await?;
    let existing_changelog = if let Some(meta) = existing.as_ref()
        && !meta.changelog.is_empty()
    {
        meta.changelog.clone()
    } else {
        read_schema_changelog_on(db).await?
    };
    if let Some(existing) = existing.as_ref()
        && existing.version > CURRENT_SCHEMA_VERSION
        && !opts.allow_downgrade
    {
        anyhow::bail!(
            "拒绝降级 SurrealDB 架构：库中当前版本为 v{}（applied_by={}），\
             高于当前程序支持的 v{}。请升级二进制或显式允许降级",
            existing.version,
            existing.applied_by,
            CURRENT_SCHEMA_VERSION
        );
    }

    let effective_variant = if opts.preserve_existing_variant {
        match existing.as_ref().map(|m| m.room_variant.as_str()) {
            Some("hd") => RoomCodeVariant::Hd,
            Some("hh") => RoomCodeVariant::Hh,
            _ if opts
                .disk_extras_dir
                .as_deref()
                .is_some_and(|dir| dir.join("zz_room_code_active.surql").is_file()) =>
            {
                RoomCodeVariant::Hd
            }
            _ => opts.room_variant,
        }
    } else {
        opts.room_variant
    };

    let disk_count = match opts.disk_extras_dir.as_deref() {
        Some(dir) => load_disk_extras_on(db, dir).await?,
        None => 0,
    };

    for (name, text) in EMBEDDED_SURQL {
        db.query(*text)
            .await
            .with_context(|| format!("灌入内置 {name} 失败（未送达持久层）"))?;
    }

    #[cfg(feature = "project_hd")]
    if effective_variant == RoomCodeVariant::Hd {
        replay_hd_room_code_on(db).await?;
    } else {
        replay_room_code_variant_on(db, effective_variant).await?;
    }
    #[cfg(not(feature = "project_hd"))]
    {
        replay_room_code_variant_on(db, effective_variant).await?;
    }

    if ensure_inst_meta_functions_on(db)
        .await
        .context("公共函数加载阶段：当前 SurrealDB database 的 inst_meta 兼容函数未就绪")?
    {
        println!("已从二进制内置定义补装缺失的 inst_meta 兼容函数");
    }

    let scripts: Vec<String> = EMBEDDED_SURQL
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    let scripts_sha256 = embedded_scripts_sha256(effective_variant);
    let applied_by = format!("aios_core/{}", env!("CARGO_PKG_VERSION"));
    let changelog_rows = build_changelog_rows(&existing_changelog);

    let update_sql = format!(
        "BEGIN TRANSACTION;\n\
         DEFINE TABLE IF NOT EXISTS {STORAGE_VERSION_TABLE} SCHEMALESS;\n\
         UPSERT {STORAGE_VERSION_RECORD} SET \
             schema_version = $schema_version, \
             room_variant = $room_variant, \
             scripts = $scripts, \
             scripts_sha256 = $scripts_sha256, \
             applied_by = $applied_by, \
             schema_updated_at = time::now(), \
             changelog = $changelog;\n\
         COMMIT TRANSACTION;"
    );
    db.query(update_sql)
        .bind(("schema_version", CURRENT_SCHEMA_VERSION))
        .bind(("room_variant", effective_variant.as_str().to_owned()))
        .bind(("scripts", scripts))
        .bind(("scripts_sha256", scripts_sha256))
        .bind(("applied_by", applied_by))
        .bind(("changelog", changelog_rows))
        .await
        .context("写入 storage_version:current 架构元信息与变更日志失败（未送达）")?
        .check()
        .context("写入 storage_version:current 架构元信息与变更日志事务失败")?;

    let cleanup_sql = format!(
        "REMOVE TABLE IF EXISTS {LEGACY_SCHEMA_META_TABLE};\n\
         REMOVE TABLE IF EXISTS {LEGACY_SCHEMA_CHANGELOG_TABLE};"
    );
    db.query(cleanup_sql)
        .await
        .context("清理已退役旧版架构表失败（未送达）")?
        .check()
        .context("清理已退役旧版架构表失败")?;

    let report = check_surreal_schema_on(db, effective_variant).await?;
    if !report.is_ready() {
        anyhow::bail!(
            "SurrealDB 架构初始化检查未通过（{}）；missing_functions={:?} missing_tables={:?} missing_changelog={:?} probe_error={:?}",
            report.summary(),
            report.missing_functions,
            report.missing_tables,
            report.missing_changelog_versions,
            report.probe_error
        );
    }

    println!(
        "已初始化 SurrealDB 架构 v{}（variant={}，内置 {} 份，磁盘扩展 {} 份，sha256={}）",
        CURRENT_SCHEMA_VERSION,
        effective_variant.as_str(),
        EMBEDDED_SURQL.len(),
        disk_count,
        &report.expected_sha256[..12],
    );
    Ok(report)
}

/// 进程主库（`SUL_DB`）版 [`init_surreal_schema_on`]。
pub async fn init_surreal_schema(opts: &SchemaInitOptions) -> anyhow::Result<SchemaCheckReport> {
    init_surreal_schema_on(&SUL_DB, opts).await
}

/// 统一数据库架构初始化检查（只读，不修改任何表或函数）。
pub async fn check_surreal_schema_on<C: Connection>(
    db: &Surreal<C>,
    expected_variant: RoomCodeVariant,
) -> anyhow::Result<SchemaCheckReport> {
    let expected_sha256 = embedded_scripts_sha256(expected_variant);
    let db_meta = read_schema_meta_on(db).await?;

    let mut changelog_versions: Vec<u32> = read_schema_changelog_on(db)
        .await?
        .into_iter()
        .map(|entry| entry.version)
        .collect();
    changelog_versions.sort_unstable();
    changelog_versions.dedup();

    let missing_changelog_versions = SCHEMA_CHANGELOG
        .iter()
        .map(|entry| entry.version)
        .filter(|version| !changelog_versions.contains(version))
        .collect::<Vec<_>>();

    let mut info_resp = db
        .query("INFO FOR DB;")
        .await
        .context("读取数据库定义清单失败（未送达）")?
        .check()
        .context("INFO FOR DB 语句失败")?;
    let info: Option<serde_json::Value> = info_resp.take(0).context("解码 INFO FOR DB 失败")?;
    let functions = info
        .as_ref()
        .and_then(|v| v.get("functions"))
        .cloned()
        .unwrap_or_default();
    let tables = info
        .as_ref()
        .and_then(|v| v.get("tables"))
        .cloned()
        .unwrap_or_default();

    let missing_functions = REQUIRED_FUNCTIONS
        .iter()
        .filter(|name| functions.get(**name).is_none())
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    let missing_tables = REQUIRED_TABLES
        .iter()
        .filter(|name| tables.get(**name).is_none())
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    let has_legacy_tables = tables.get(LEGACY_SCHEMA_META_TABLE).is_some()
        || tables.get(LEGACY_SCHEMA_CHANGELOG_TABLE).is_some();

    let probe_sql = "\
        RETURN fn::refno_u64(type::record('pe','1_1'));\n\
        RETURN fn::anc_u64(type::record('pe','__schema_check__'));\n\
        RETURN fn::tree_idx_db_ready(0);\n\
        RETURN fn::ancestors(type::record('pe','__schema_check__'));\n\
        RETURN fn::ancestors_with_world(type::record('pe','__schema_check__'));\n\
        RETURN fn::subtree(type::record('pe','__schema_check__'));\n\
        RETURN fn::subtree_depth(type::record('pe','__schema_check__'), 1, 2);\n\
        RETURN fn::find_deep_children_types(type::record('pe','__schema_check__'), ['SITE']);";
    let probe_error = match db.query(probe_sql).await {
        Err(error) => Some(format!("架构探针未送达: {error}")),
        Ok(response) => match response.check() {
            Ok(_) => None,
            Err(error) => Some(format!("架构探针执行失败: {error}")),
        },
    };

    let status = match db_meta.as_ref() {
        None => SchemaCheckStatus::Uninitialized,
        Some(meta) if meta.version > CURRENT_SCHEMA_VERSION => SchemaCheckStatus::NewerThanCode,
        Some(meta) if meta.version < CURRENT_SCHEMA_VERSION => SchemaCheckStatus::Outdated,
        Some(meta)
            if meta.room_variant != expected_variant.as_str()
                || meta.scripts_sha256 != expected_sha256
                || has_legacy_tables
                || !missing_functions.is_empty()
                || !missing_tables.is_empty()
                || !missing_changelog_versions.is_empty()
                || probe_error.is_some() =>
        {
            SchemaCheckStatus::Drifted
        }
        Some(_) => SchemaCheckStatus::Ready,
    };

    Ok(SchemaCheckReport {
        status,
        expected_version: CURRENT_SCHEMA_VERSION,
        expected_variant,
        expected_sha256,
        db_meta,
        changelog_versions,
        missing_changelog_versions,
        missing_functions,
        missing_tables,
        probe_error,
    })
}

/// 进程主库（`SUL_DB`）版 [`check_surreal_schema_on`]。
pub async fn check_surreal_schema(
    expected_variant: RoomCodeVariant,
) -> anyhow::Result<SchemaCheckReport> {
    check_surreal_schema_on(&SUL_DB, expected_variant).await
}

/// 按显式口径重放 `fn::room_code` 定义。
///
/// 目录序里 `fn_query_room_code_hh.surql` 排在 `fn_query_room_code.surql` 之后；
/// `Hd` 口径需在整套脚本加载后重放 `HD_ROOM_CODE` 以覆盖同名函数。
pub async fn replay_room_code_variant_on<C: Connection>(
    db: &Surreal<C>,
    variant: RoomCodeVariant,
) -> anyhow::Result<()> {
    let script = match variant {
        RoomCodeVariant::Hd => HD_ROOM_CODE,
        RoomCodeVariant::Hh => HH_ROOM_CODE,
    };
    db.query(script)
        .await
        .context("重放内置房间码函数 fn::room_code 失败（未送达持久层）")?;
    Ok(())
}

/// 按当前构建特性重放 `hd` 版 `fn::room_code`（兼容旧调用点；`project_hd` 未启用时为空操作）。
///
/// 注意：错误文案中的 `"重放内置 hd 版 fn::room_code"` 仅在 `#[cfg(feature = "project_hd")]` 下编入二进制，
/// 供 `stack.ps1` / `stack.sh` 检测后端构建是否启用 `project_hd`（不可移到无 feature 门控的路径）。
pub async fn replay_hd_room_code_on<C: Connection>(db: &Surreal<C>) -> anyhow::Result<()> {
    #[cfg(feature = "project_hd")]
    {
        db.query(HD_ROOM_CODE)
            .await
            .context("重放内置 hd 版 fn::room_code 失败（未送达持久层）")?;
    }
    #[cfg(not(feature = "project_hd"))]
    let _ = db;
    Ok(())
}

/// 统一公共函数与架构初始化入口（进程主库 `SUL_DB`）。
///
/// 内部委托 [`init_surreal_schema`]：不再强依赖 CWD 下的 `resource/surreal` 目录，
/// 直接灌入 `aios_core` 编译期内置脚本并写入架构版本与变更日志。
pub async fn define_common_functions() -> anyhow::Result<()> {
    define_common_functions_on(&SUL_DB).await
}

/// [`define_common_functions`] 的显式连接句柄版。
///
/// 未开启 `project_hd` 的调用方（如默认特性的 `rs-server`）会自动保留库中既有的 `room_variant`
/// 或 `resource/surreal/zz_room_code_active.surql` 指定的 HD 口径，避免后启动进程覆盖房间码口径。
pub async fn define_common_functions_on(db: &Surreal<Any>) -> anyhow::Result<()> {
    let mut opts = SchemaInitOptions::default();
    opts.preserve_existing_variant = cfg!(not(feature = "project_hd"));
    init_surreal_schema_on(db, &opts).await?;
    Ok(())
}

async fn function_exists<C: Connection>(
    db: &Surreal<C>,
    name: &str,
    _probe: &str,
) -> anyhow::Result<bool> {
    let mut response = db
        .query("INFO FOR DB;")
        .await
        .with_context(|| format!("探测当前 SurrealDB 的 {name} 失败"))?
        .check()
        .with_context(|| format!("执行 INFO FOR DB 探测 {name} 失败"))?;
    let info: Option<serde_json::Value> = response
        .take(0)
        .with_context(|| format!("解码 INFO FOR DB 探测 {name} 失败"))?;
    let key = name.strip_prefix("fn::").unwrap_or(name);
    Ok(info
        .as_ref()
        .and_then(|v| v.get("functions"))
        .and_then(|f| f.get(key))
        .is_some())
}

async fn define_checked<C: Connection>(
    db: &Surreal<C>,
    name: &str,
    sql: &str,
) -> anyhow::Result<()> {
    db.query(sql)
        .await
        .with_context(|| format!("向当前 SurrealDB 发送内置 {name} 定义失败"))?
        .check()
        .with_context(|| format!("当前 SurrealDB 拒绝内置 {name} 定义"))?;
    Ok(())
}

/// Ensure the two functions used by the materialized `inst_relate.anc` column.
///
/// Existing definitions are never overwritten. Missing definitions are loaded
/// from SQL compiled into `aios_core`, so an old deployment copy of
/// `common.surql` cannot make DESI finalization fail later.
pub async fn ensure_inst_meta_functions_on<C: Connection>(db: &Surreal<C>) -> anyhow::Result<bool> {
    define_checked(db, "table pe", "DEFINE TABLE IF NOT EXISTS pe SCHEMALESS;").await?;
    let refno_probe = "RETURN fn::refno_u64(type::record('pe','1_1'));";
    let anc_probe = "RETURN fn::anc_u64(type::record('pe','1_1'));";
    let mut installed = false;
    if !function_exists(db, "fn::refno_u64", refno_probe).await? {
        define_checked(db, "fn::refno_u64", REFNO_U64_DEFINE).await?;
        installed = true;
    }
    if !function_exists(db, "fn::anc_u64", anc_probe).await? {
        define_checked(db, "fn::anc_u64", ANC_U64_DEFINE).await?;
        installed = true;
    }

    let mut missing = Vec::new();
    if !function_exists(db, "fn::refno_u64", refno_probe).await? {
        missing.push("fn::refno_u64");
    }
    if !function_exists(db, "fn::anc_u64", anc_probe).await? {
        missing.push("fn::anc_u64");
    }
    if !missing.is_empty() {
        anyhow::bail!(
            "SurrealDB 内置兼容函数复检失败：当前 database 缺少 {}",
            missing.join(", ")
        );
    }
    Ok(installed)
}

#[cfg(test)]
mod inst_meta_compat_tests {
    use super::*;
    use surrealdb::engine::local::{Db, Mem};

    async fn mem_db(name: &str) -> Surreal<Db> {
        let db = Surreal::new::<Mem>(()).await.expect("create mem db");
        db.use_ns("inst_meta_compat")
            .use_db(name)
            .await
            .expect("select mem db");
        db
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn embedded_set_mirrors_resource_surreal_and_changelog_is_monotonic() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resource/surreal");
        let mut on_disk = std::fs::read_dir(&dir)
            .expect("aios_core/resource/surreal 必须存在")
            .map(|entry| entry.expect("读目录项").file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        on_disk.sort();
        let embedded: Vec<String> = EMBEDDED_SURQL
            .iter()
            .map(|(name, _)| (*name).to_string())
            .collect();
        assert_eq!(
            embedded, on_disk,
            "EMBEDDED_SURQL 与 aios_core/resource/surreal 不一致"
        );

        let mut prev = 0u32;
        for entry in SCHEMA_CHANGELOG {
            assert!(
                entry.version > prev,
                "SCHEMA_CHANGELOG 版本号必须严格递增: prev={prev} cur={}",
                entry.version
            );
            assert!(!entry.title.trim().is_empty());
            assert!(!entry.summary.trim().is_empty());
            prev = entry.version;
        }
        assert_eq!(
            prev, CURRENT_SCHEMA_VERSION,
            "SCHEMA_CHANGELOG 末项版本必须等于 CURRENT_SCHEMA_VERSION"
        );
    }

    #[tokio::test]
    async fn unified_init_records_version_changelog_and_blocks_downgrade() {
        let db = mem_db("unified_schema_init").await;

        let before = check_surreal_schema_on(&db, RoomCodeVariant::Hd)
            .await
            .expect("preflight check");
        assert_eq!(before.status, SchemaCheckStatus::Uninitialized);

        let report = init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(RoomCodeVariant::Hd))
            .await
            .expect("init schema hd");
        assert_eq!(report.status, SchemaCheckStatus::Ready);
        assert_eq!(report.expected_version, CURRENT_SCHEMA_VERSION);
        assert!(report.missing_functions.is_empty());
        assert!(report.missing_tables.is_empty());
        assert!(report.missing_changelog_versions.is_empty());
        assert!(report.probe_error.is_none());

        let meta = read_schema_meta_on(&db)
            .await
            .expect("read meta")
            .expect("meta exists");
        assert_eq!(meta.version, CURRENT_SCHEMA_VERSION);
        assert_eq!(meta.room_variant, "hd");
        assert_eq!(meta.scripts.len(), EMBEDDED_SURQL.len());
        assert_eq!(
            meta.scripts_sha256,
            embedded_scripts_sha256(RoomCodeVariant::Hd)
        );
        assert!(meta.updated_at.is_some());

        let changelog = read_schema_changelog_on(&db)
            .await
            .expect("read changelog");
        assert_eq!(changelog.len(), SCHEMA_CHANGELOG.len());
        assert_eq!(
            changelog.last().map(|row| row.version),
            Some(CURRENT_SCHEMA_VERSION)
        );
        let first_applied_at = changelog[0].applied_at.clone();
        assert!(first_applied_at.is_some());

        // 刚初始化 SurrealQL 架构时，不应写入存储形状字段 version（兼容 rs-server 判老库/新库契约）。
        let storage_ver: Option<u32> = db
            .query(format!(
                "SELECT VALUE version FROM ONLY {STORAGE_VERSION_RECORD};"
            ))
            .await
            .expect("query storage_version.version")
            .check()
            .expect("check storage_version.version")
            .take(0)
            .expect("decode storage_version.version");
        assert_eq!(
            storage_ver, None,
            "init_surreal_schema_on 不得擅自写存储形状字段 version"
        );

        let mut info_resp = db
            .query("INFO FOR DB;")
            .await
            .expect("info for db")
            .check()
            .expect("info check");
        let info: Option<serde_json::Value> = info_resp.take(0).expect("decode info");
        let tables = info
            .as_ref()
            .and_then(|v| v.get("tables"))
            .and_then(serde_json::Value::as_object)
            .expect("tables object");
        assert!(tables.contains_key(STORAGE_VERSION_TABLE));
        assert!(!tables.contains_key(LEGACY_SCHEMA_META_TABLE));
        assert!(!tables.contains_key(LEGACY_SCHEMA_CHANGELOG_TABLE));

        // 幂等重跑保留已有 changelog 的 applied_at
        let again = init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(RoomCodeVariant::Hd))
            .await
            .expect("idempotent re-init");
        assert_eq!(again.status, SchemaCheckStatus::Ready);
        let changelog_again = read_schema_changelog_on(&db)
            .await
            .expect("read changelog again");
        assert_eq!(changelog_again[0].applied_at, first_applied_at);

        // 口径不一致时检查应报 Drifted
        let wrong_variant = check_surreal_schema_on(&db, RoomCodeVariant::Hh)
            .await
            .expect("check wrong variant");
        assert_eq!(wrong_variant.status, SchemaCheckStatus::Drifted);

        // 未启用 project_hd 的外部进程以 preserve_existing_variant=true 重跑时，不得把既有 hd 库覆盖成 hh
        let mut preserve_opts = SchemaInitOptions::embedded_only(RoomCodeVariant::Hh);
        preserve_opts.preserve_existing_variant = true;
        let preserved = init_surreal_schema_on(&db, &preserve_opts)
            .await
            .expect("preserve existing hd variant");
        assert_eq!(preserved.status, SchemaCheckStatus::Ready);
        assert_eq!(preserved.expected_variant, RoomCodeVariant::Hd);
        assert_eq!(
            preserved.db_meta.as_ref().map(|m| m.room_variant.as_str()),
            Some("hd")
        );

        // 库内版本高于二进制时，检查报 NewerThanCode 且初始化默认拒绝降级
        db.query(format!(
            "UPDATE {STORAGE_VERSION_RECORD} SET schema_version = {};",
            CURRENT_SCHEMA_VERSION + 1
        ))
        .await
        .expect("bump version")
        .check()
        .expect("bump check");
        let newer = check_surreal_schema_on(&db, RoomCodeVariant::Hd)
            .await
            .expect("check newer");
        assert_eq!(newer.status, SchemaCheckStatus::NewerThanCode);
        let err = init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(RoomCodeVariant::Hd))
            .await
            .expect_err("must reject downgrade by default");
        assert!(err.to_string().contains("拒绝降级"), "{err:#}");
    }

    #[tokio::test]
    async fn migrates_legacy_v4_tables_into_storage_version_without_clobbering_storage_fields() {
        let db = mem_db("migrate_legacy_v4").await;

        db.query(
            r#"
            UPSERT storage_version:current MERGE {
                version: 1,
                shape: 'sh',
                rebuild: 'rb'
            };
            UPSERT surreal_schema_meta:current SET
                version = 4,
                room_variant = 'hd',
                scripts = ['common.surql'],
                scripts_sha256 = 'old-sha',
                applied_by = 'aios_core/0.2.0',
                updated_at = '2026-12-04T08:00:00Z';
            UPSERT surreal_schema_changelog:1 SET version = 1, date = '2026-08-07', title = 'v1', summary = 's1', breaking = false, applied_at = '2026-08-07T00:00:00Z';
            UPSERT surreal_schema_changelog:2 SET version = 2, date = '2026-10-30', title = 'v2', summary = 's2', breaking = false, applied_at = '2026-10-30T00:00:00Z';
            UPSERT surreal_schema_changelog:3 SET version = 3, date = '2026-12-04', title = 'v3', summary = 's3', breaking = false, applied_at = '2026-12-04T01:00:00Z';
            UPSERT surreal_schema_changelog:4 SET version = 4, date = '2026-12-04', title = 'v4', summary = 's4', breaking = false, applied_at = '2026-12-04T02:00:00Z';
            "#,
        )
        .await
        .expect("seed legacy v4 reaches db")
        .check()
        .expect("seed legacy v4 executes");

        let pre = check_surreal_schema_on(&db, RoomCodeVariant::Hd)
            .await
            .expect("check pre-migration");
        assert_eq!(pre.status, SchemaCheckStatus::Outdated);

        let report = init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(RoomCodeVariant::Hd))
            .await
            .expect("migrate v4 -> v5");
        assert_eq!(report.status, SchemaCheckStatus::Ready);
        assert_eq!(report.expected_version, CURRENT_SCHEMA_VERSION);

        use crate::rs_surreal::IndexedResultsSerdeExt;
        #[derive(Deserialize)]
        struct UnifiedStorageRow {
            version: Option<u32>,
            shape: Option<String>,
            rebuild: Option<String>,
            schema_version: Option<u32>,
            room_variant: Option<String>,
            #[serde(default)]
            changelog: Vec<StoredSchemaChangelog>,
        }
        let row: Option<UnifiedStorageRow> = db
            .query("SELECT * FROM ONLY storage_version:current;")
            .await
            .expect("select unified")
            .check()
            .expect("select unified check")
            .take_serde(0)
            .expect("decode unified");
        let row = row.expect("storage_version:current exists");
        assert_eq!(row.version, Some(1));
        assert_eq!(row.shape.as_deref(), Some("sh"));
        assert_eq!(row.rebuild.as_deref(), Some("rb"));
        assert_eq!(row.schema_version, Some(CURRENT_SCHEMA_VERSION));
        assert_eq!(row.room_variant.as_deref(), Some("hd"));
        assert_eq!(row.changelog.len(), SCHEMA_CHANGELOG.len());
        assert_eq!(
            row.changelog[0].applied_at.as_deref(),
            Some("2026-08-07T00:00:00Z")
        );
        assert_eq!(
            row.changelog[3].applied_at.as_deref(),
            Some("2026-12-04T02:00:00Z")
        );
        assert!(row.changelog[4].applied_at.is_some());

        let mut info_resp = db
            .query("INFO FOR DB;")
            .await
            .expect("info for db")
            .check()
            .expect("info check");
        let info: Option<serde_json::Value> = info_resp.take(0).expect("decode info");
        let tables = info
            .as_ref()
            .and_then(|v| v.get("tables"))
            .and_then(serde_json::Value::as_object)
            .expect("tables object");
        assert!(tables.contains_key(STORAGE_VERSION_TABLE));
        assert!(!tables.contains_key(LEGACY_SCHEMA_META_TABLE));
        assert!(!tables.contains_key(LEGACY_SCHEMA_CHANGELOG_TABLE));
    }

    #[tokio::test]
    async fn migrated_core_ancestors_and_material_scripts_use_tree_idx() {
        use crate::RefU64;
        use crate::RefnoEnum;
        use crate::rs_surreal::query::{
            get_ancestor_attmaps_on, get_ancestor_types_on, query_ancestor_refnos_on,
        };

        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem any");
        db.use_ns("inst_meta_compat_tests")
            .use_db("core_tree_idx_parity")
            .await
            .expect("select db");
        init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(RoomCodeVariant::Hd))
            .await
            .expect("init schema v4");

        // 加载已迁移到 tree_idx 的材料表与统计脚本，证明语法与运行语义在 mem:// 上均可执行。
        for script in [
            include_str!("material_list/gy/gy_equip.surql"),
            include_str!("material_list/dq/dq_stru.surql"),
            include_str!("material_list/eq/eq_common.surql"),
            include_str!("material_list/tx/tx_sb.surql"),
            include_str!("material_list/tf/hvac.surql"),
            include_str!("material_list/yk/yk_common.surql"),
            include_str!("mat_stastitcs/HVAC/HVAC.surql"),
        ] {
            // 材料表脚本首句为无 IF EXISTS 的 REMOVE FUNCTION，新库上首句报 FcNotFound 属预期，
            // 后续 DEFINE FUNCTION 会继续执行，下方真实调用各函数验证定义均已生效。
            db.query(script).await.expect("load material surql");
        }

        let r = |n: u32| RefU64::from_two_nums(24381, n);
        let world = r(0);
        let site = r(10);
        let zone = r(20);
        let equi = r(30);
        let sube = r(40);
        let nozz = r(50);

        let p_site = site.0 as i64;
        let p_zone = zone.0 as i64;
        let p_equi = equi.0 as i64;
        let p_sube = sube.0 as i64;
        let p_nozz = nozz.0 as i64;

        // 刻意不建任何 pe_owner 边，证明祖先与多跳子孙完全经 tree_idx 命中。
        db.query(format!(
            r#"
            CREATE dbnum_watermark:7997 SET dbnum = 7997, db_type = 'DESI', applied_sesno = 10, sesno = 10;
            CREATE tree_idx_state:7997 SET sesno = 10, layout = 2, rows = 5;
            CREATE WORL:⟨24381_0⟩ SET TYPE = 'WORL', REFNO = pe:⟨24381_0⟩;
            CREATE SITE:⟨24381_10⟩ SET TYPE = 'SITE', REFNO = pe:⟨24381_10⟩, NAME = '/1RX-A-B-C';
            CREATE ZONE:⟨24381_20⟩ SET TYPE = 'ZONE', REFNO = pe:⟨24381_20⟩, NAME = '/1RX-INST-Z01';
            CREATE EQUI:⟨24381_30⟩ SET TYPE = 'EQUI', REFNO = pe:⟨24381_30⟩, NAME = '/EQ1';
            CREATE SUBE:⟨24381_40⟩ SET TYPE = 'SUBE', REFNO = pe:⟨24381_40⟩, NAME = '/SUB1';
            CREATE NOZZ:⟨24381_50⟩ SET TYPE = 'NOZZ', REFNO = pe:⟨24381_50⟩, NAME = '/N1', POS = [1.0, 2.0, 3.0];
            CREATE pe:⟨24381_0⟩ SET dbnum = 7997, noun = 'WORL', refno = WORL:⟨24381_0⟩, deleted = false;
            CREATE pe:⟨24381_10⟩ SET dbnum = 7997, noun = 'SITE', name = '/1RX-A-B-C', owner = pe:⟨24381_0⟩, refno = SITE:⟨24381_10⟩, deleted = false;
            CREATE pe:⟨24381_20⟩ SET dbnum = 7997, noun = 'ZONE', name = '/1RX-INST-Z01', owner = pe:⟨24381_10⟩, refno = ZONE:⟨24381_20⟩, deleted = false;
            CREATE pe:⟨24381_30⟩ SET dbnum = 7997, noun = 'EQUI', name = '/EQ1', owner = pe:⟨24381_20⟩, refno = EQUI:⟨24381_30⟩, deleted = false;
            CREATE pe:⟨24381_40⟩ SET dbnum = 7997, noun = 'SUBE', name = '/SUB1', owner = pe:⟨24381_30⟩, refno = SUBE:⟨24381_40⟩, deleted = false;
            CREATE pe:⟨24381_50⟩ SET dbnum = 7997, noun = 'NOZZ', name = '/N1', owner = pe:⟨24381_40⟩, refno = NOZZ:⟨24381_50⟩, deleted = false;
            CREATE tree_idx:[7997, {p_site}] SET target = pe:⟨24381_10⟩, noun = 'SITE';
            CREATE tree_idx:[7997, {p_site}, {p_zone}] SET target = pe:⟨24381_20⟩, noun = 'ZONE';
            CREATE tree_idx:[7997, {p_site}, {p_zone}, {p_equi}] SET target = pe:⟨24381_30⟩, noun = 'EQUI';
            CREATE tree_idx:[7997, {p_site}, {p_zone}, {p_equi}, {p_sube}] SET target = pe:⟨24381_40⟩, noun = 'SUBE';
            CREATE tree_idx:[7997, {p_site}, {p_zone}, {p_equi}, {p_sube}, {p_nozz}] SET target = pe:⟨24381_50⟩, noun = 'NOZZ';
            "#
        ))
        .await
        .expect("seed tree_idx")
        .check()
        .expect("seed statements");

        let anc_refnos = query_ancestor_refnos_on(&db, RefnoEnum::from(nozz))
            .await
            .expect("query_ancestor_refnos_on");
        assert_eq!(
            anc_refnos,
            vec![
                RefnoEnum::from(nozz),
                RefnoEnum::from(sube),
                RefnoEnum::from(equi),
                RefnoEnum::from(zone),
                RefnoEnum::from(site),
                RefnoEnum::from(world),
            ],
            "必须包含顶部 WORL 以保持 spatial::get_world_mat4 对 SITE 位姿的计算语义"
        );

        let anc_types = get_ancestor_types_on(&db, RefnoEnum::from(nozz))
            .await
            .expect("get_ancestor_types_on");
        assert_eq!(anc_types, vec!["NOZZ", "SUBE", "EQUI", "ZONE", "SITE", "WORL"]);

        let anc_atts = get_ancestor_attmaps_on(&db, RefnoEnum::from(nozz))
            .await
            .expect("get_ancestor_attmaps_on");
        assert_eq!(anc_atts.len(), 6);
        assert_eq!(anc_atts[0].get_type_str(), "NOZZ");
        assert_eq!(anc_atts[4].get_type_str(), "SITE");
        assert_eq!(anc_atts[5].get_type_str(), "WORL");

        // 测试材料表函数：2 跳 NOZZ / SUBE 子孙 + 3 跳向上 hvac_zone_name_splits + 短链空安全。
        let mut resp = db
            .query(
                "RETURN fn::find_group_sube_children(pe:⟨24381_30⟩);\
                 RETURN fn::hvac_zone_name_splits(pe:⟨24381_50⟩);\
                 RETURN fn::hvac_zone_name_splits(pe:⟨24381_10⟩);\
                 RETURN fn::gy_equip([pe:⟨24381_30⟩]);\
                 RETURN fn::tx_sb([pe:⟨24381_50⟩]);",
            )
            .await
            .expect("run material functions")
            .check()
            .expect("material functions execute");
        let sube_children: Vec<RefnoEnum> = resp.take(0).expect("sube children");
        assert_eq!(sube_children, vec![RefnoEnum::from(nozz)]);
        let zone_splits: Vec<String> = resp.take(1).expect("zone splits");
        assert_eq!(zone_splits, vec!["/1RX", "INST", "Z01"]);
        let short_splits: Vec<String> = resp.take(2).expect("short chain safe");
        assert_eq!(short_splits, vec![""]);
        let equip_rows: Vec<serde_json::Value> = resp.take(3).expect("gy_equip");
        assert_eq!(equip_rows.len(), 1);
        assert_eq!(equip_rows[0]["nozz_cref"], serde_json::json!(["/N1"]));
        let tx_rows: Vec<serde_json::Value> = resp.take(4).expect("tx_sb");
        assert_eq!(tx_rows.len(), 1);
    }

    #[tokio::test]
    async fn missing_inst_meta_functions_are_installed_and_idempotent() {
        let db = mem_db("missing").await;

        assert!(
            ensure_inst_meta_functions_on(&db)
                .await
                .expect("install missing functions")
        );
        assert!(
            !ensure_inst_meta_functions_on(&db)
                .await
                .expect("second ensure is a no-op")
        );

        let mut response = db
            .query(
                "RETURN fn::refno_u64(type::record('pe','1_2'));\
                 RETURN fn::anc_u64(type::record('pe','__missing__'));",
            )
            .await
            .expect("probe installed functions")
            .check()
            .expect("installed functions execute");
        assert_eq!(
            response.take::<Option<i64>>(0).expect("refno result"),
            Some(4_294_967_298)
        );
        assert_eq!(
            response.take::<Vec<i64>>(1).expect("ancestor result"),
            Vec::<i64>::new()
        );
    }

    #[tokio::test]
    async fn existing_inst_meta_functions_are_not_overwritten() {
        let db = mem_db("existing").await;
        db.query(
            "DEFINE FUNCTION OVERWRITE fn::refno_u64($r: record) { RETURN 7; };\
             DEFINE FUNCTION OVERWRITE fn::anc_u64($r: record) { RETURN [8]; };",
        )
        .await
        .expect("define custom functions")
        .check()
        .expect("custom definitions execute");

        assert!(
            !ensure_inst_meta_functions_on(&db)
                .await
                .expect("existing functions remain")
        );

        let mut response = db
            .query(
                "RETURN fn::refno_u64(type::record('pe','1_2'));\
                 RETURN fn::anc_u64(type::record('pe','1_2'));",
            )
            .await
            .expect("call custom functions")
            .check()
            .expect("custom functions still execute");
        assert_eq!(
            response.take::<Option<i64>>(0).expect("custom refno"),
            Some(7)
        );
        assert_eq!(response.take::<Vec<i64>>(1).expect("custom anc"), vec![8]);
    }

    #[tokio::test]
    async fn checked_define_surfaces_statement_errors() {
        let db = mem_db("invalid_definition").await;
        let error = define_checked(&db, "fn::broken", "THROW 'broken embedded definition';")
            .await
            .expect_err("invalid embedded definition must fail during loading");

        assert!(
            error
                .to_string()
                .contains("当前 SurrealDB 拒绝内置 fn::broken 定义"),
            "unexpected error: {error:#}"
        );
    }
}

/// 定义数据库编号事件
///
/// 当创建新的 pe 记录时,会触发此事件来更新 dbnum_info_table 表中的信息
///
/// # 错误
///
/// 如果数据库操作失败,将返回错误
pub async fn define_dbnum_event() -> anyhow::Result<()> {
    define_dbnum_event_on(&SUL_DB).await
}

/// [`define_dbnum_event`] 的显式句柄版（ADR-017 暂存库初始化用）。
pub async fn define_dbnum_event_on(db: &Surreal<Any>) -> anyhow::Result<()> {
    db
        .query(r#"
        DEFINE EVENT OVERWRITE update_dbnum_event ON pe WHEN $event = "CREATE" OR $event = "UPDATE" OR $event = "DELETE" THEN {
            -- 获取当前记录的 dbnum
            LET $dbnum = $value.dbnum;
            LET $id = record::id($value.id);
            let $ref_0 = array::at($id, 0);
            let $ref_1 = array::at($id, 1);
            let $is_delete = $value.deleted and $event = "UPDATE";
            let $max_sesno = if $after.sesno > $before.sesno?:0 { $after.sesno } else { $before.sesno };
            -- 根据事件类型处理  type::record("dbnum_info_table", $ref_0)
            IF $event = "CREATE"   {
                UPSERT type::record('dbnum_info_table', $ref_0) SET
                    dbnum = $dbnum,
                    count = count?:0 + 1,
                    sesno = $max_sesno,
                    max_ref1 = $ref_1;
            } ELSE IF $event = "DELETE" OR $is_delete  {
                UPSERT type::record('dbnum_info_table', $ref_0) SET
                    count = count - 1,
                    sesno = $max_sesno,
                    max_ref1 = $ref_1
                WHERE count > 0;
            };
        };
        "#)
        .await?;
    Ok(())
}
