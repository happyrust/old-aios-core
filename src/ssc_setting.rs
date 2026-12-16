use crate::aios_db_mgr::PdmsDataInterface;
use crate::aios_db_mgr::aios_mgr::AiosDBMgr;
use crate::options::DbOption;
use crate::pdms_types::UdaMajorType::S;
use crate::pdms_types::{PdmsElement, PdmsNodeTrait};
use crate::pe::SPdmsElement;
use crate::room::algorithm::{RoomInfo, query_all_room_name};
use crate::table_const::{PBS_OWNER, PBS_TABLE, PDMS_MAJOR};
use crate::tool::hash_tool::{hash_str, hash_two_str};
use crate::types::*;
use crate::{
    DBType, SUL_DB, get_db_option, get_mdb_world_site_pes, insert_into_table,
    insert_into_table_with_chunks, insert_pe_into_table_with_chunks, insert_relate_to_table,
    query_ele_filter_deep_children, query_filter_deep_children, rs_surreal,
};
use anyhow::anyhow;
use bevy_ecs::resource::Resource;
#[cfg(feature = "excel")]
use calamine::{RangeDeserializerBuilder, Reader, Xlsx, open_workbook};
use dashmap::DashMap;
use itertools::Itertools;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_with::DisplayFromStr;
use serde_with::serde_as;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::str::FromStr;
use std::sync::mpsc;
use std::sync::mpsc::Sender;
use std::thread;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::types::{RecordId, ToSql};
use tokio::task;
use tokio::task::JoinHandle;

#[derive(Resource, Serialize, Deserialize, PartialEq, Debug, Default, Clone)]
pub struct SiteData {
    pub refno: RefU64,
    pub name: String,
    pub is_selected: bool,
}

#[derive(Resource, Serialize, Deserialize, Debug, Default, Clone)]
pub struct SiteVec {
    pub data: Vec<SiteData>,
}

#[derive(Resource, Serialize, Deserialize, Debug, Default, Clone)]
pub struct SelectedSiteVec {
    pub data: Vec<SiteData>,
}

#[derive(Resource, Serialize, Deserialize, Debug, Default, Clone)]
pub struct FlagSiteVec {
    pub data: Vec<SiteData>,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct PdmsMajor {
    pub site: RefU64,
    pub major: String,
    // site下zone对应的专业代码
    pub zone: HashMap<RefU64, String>,
}

#[serde_as]
#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct PbsMajorValue {
    pub id: RefU64,
    pub noun: String,
    pub major: String,
}
crate::impl_surreal_value_via_serde!(PbsMajorValue);

#[cfg(feature = "excel")]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PbsConfig {
    pub code: Option<String>,
    pub name: Option<String>,
    pub att_type: Option<String>,
    pub site_pdms_name: Option<String>,
    pub zone_code: Option<String>,
    pub zone_name: Option<String>,
    pub zone_att_type: Option<String>,
    pub zone_pdms_name: Option<String>,
}

#[cfg(feature = "excel")]
impl PbsConfig {
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.code.is_some() && self.name.is_some() && self.att_type.is_some()
    }
}

#[cfg(feature = "excel")]
#[derive(Serialize, Deserialize, Clone, Default)]
pub(crate) struct SscLevel {
    pub name: Option<String>,
    pub att_type: Option<String>,
    pub owner: Option<String>,
}

#[cfg(feature = "excel")]
impl SscLevel {
    pub fn is_valid(&self) -> bool {
        if self.name.is_none() || self.att_type.is_none() {
            return false;
        }
        true
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub enum SaveDatabaseChannelMsg {
    // 插入数据  表名和数据
    InsertSql(String, String),
    // 插入数据  表名和数据
    InsertPbsElements(String, Vec<PbsElement>),
    // 插入relate数据
    InsertRelateSql(Vec<String>),
    // 结束
    Quit,
}

/// 设置site和zone所属的专业
#[cfg(feature = "excel")]
pub async fn gen_pdms_major_table() -> anyhow::Result<()> {
    // 读取专业配置表
    let major_codes = get_room_level_from_excel_refactor().await?.name_code_map;
    // 找到所有的site和zone
    let mut site_children_map = HashMap::new();
    let db_option = get_db_option();
    let mdb = db_option.mdb_name();
    let sites = get_mdb_world_site_pes(mdb, DBType::DESI).await?;
    let mut site_name_map = HashMap::new();
    for site in sites {
        let Ok(children) = rs_surreal::get_children_pes(site.refno).await else {
            continue;
        };
        for child in children {
            if child.noun != "ZONE".to_string() {
                continue;
            };
            site_children_map
                .entry(site.refno)
                .or_insert_with(Vec::new)
                .push(child);
        }
        site_name_map.entry(site.refno).or_insert(site.name);
    }
    // 给site和zone赋上对应的code
    let mut result = Vec::new();
    for codes in major_codes.into_iter().rev() {
        // 给site赋值
        for site in site_children_map.keys() {
            let Some(site_name) = site_name_map.get(site) else {
                continue;
            };
            if site_name.contains(&codes.site_name) {
                // let mut zone_majors = HashMap::new();
                result.push(PbsMajorValue {
                    id: site.refno(),
                    noun: "SITE".to_string(),
                    major: codes.site_code.clone(),
                });
                // 给zone赋值
                for (major_name, major_code) in &codes.zone_map {
                    for zone in site_children_map.get(&site).unwrap() {
                        if zone.name.contains(major_name) {
                            // zone_majors.entry(zone.refno).or_insert(major_code.clone());
                            result.push(PbsMajorValue {
                                id: zone.refno(),
                                noun: zone.noun.clone(),
                                major: major_code.clone(),
                            })
                        }
                    }
                }
                // 方便测试查看使用
                // result.push(PdmsMajor {
                //     site: *site,
                //     major: codes.site_code.clone(),
                //     zone: zone_majors,
                // })
            }
        }
    }
    // 将分配好的专业代码保存到数据库中
    let json = serde_json::to_string(&result)?;
    insert_into_table(&SUL_DB, PDMS_MAJOR, &json).await?;
    Ok(())
}

/// 设置site和zone所属的专业
#[cfg(feature = "excel")]
pub async fn set_pdms_major_code(aios_mgr: &AiosDBMgr) -> anyhow::Result<()> {
    // 读取专业配置表
    let major_codes = get_room_level_from_excel_refactor().await?.name_code_map;
    // 找到所有的site和zone
    let mut site_children_map = HashMap::new();
    let mdb = if aios_mgr.db_option.mdb_name.starts_with("/") {
        aios_mgr.db_option.mdb_name.clone()
    } else {
        format!("/{}", aios_mgr.db_option.mdb_name)
    };
    let sites = get_mdb_world_site_pes(mdb, DBType::DESI).await?;
    let mut site_name_map = HashMap::new();
    for site in sites {
        let Ok(children) = aios_mgr.get_children(site.refno()).await else {
            continue;
        };
        for child in children {
            if child.noun != "ZONE".to_string() {
                continue;
            };
            site_children_map
                .entry(site.refno())
                .or_insert_with(Vec::new)
                .push(child);
        }
        site_name_map.entry(site.refno()).or_insert(site.name);
    }
    // 给site和zone赋上对应的code
    let mut result = Vec::new();
    let mut set = HashSet::new();
    for codes in major_codes.into_iter().rev() {
        // 给site赋值
        for site in site_children_map.keys() {
            let Some(site_name) = site_name_map.get(site) else {
                continue;
            };
            if site_name.contains(&codes.site_name) {
                // let mut zone_majors = HashMap::new();
                result.push(PbsMajorValue {
                    id: *site,
                    noun: "SITE".to_string(),
                    major: codes.site_code.clone(),
                });
                set.insert(*site);
                // 给zone赋值
                for (major_name, major_code) in &codes.zone_map {
                    for zone in site_children_map.get(&site).unwrap() {
                        if zone.name.contains(major_name) {
                            // zone_majors.entry(zone.refno()).or_insert(major_code.clone());
                            result.push(PbsMajorValue {
                                id: zone.refno.refno(),
                                noun: zone.noun.clone(),
                                major: major_code.clone(),
                            })
                        }
                    }
                }
                // 方便测试查看使用
                // result.push(PdmsMajor {
                //     site: *site,
                //     major: codes.site_code.clone(),
                //     zone: zone_majors,
                // })
            }
        }
    }
    // 将分配好的专业代码保存到数据库中
    let json = serde_json::to_string(&result)?;
    insert_into_table(&SUL_DB, PDMS_MAJOR, &json).await?;
    Ok(())
}

/// ssc专业配置excel表 返回的对应数据
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[cfg(feature = "excel")]
pub struct SscMajorCodeConfig {
    /// key : site 的 name (中文名) value : site 下对应的zone 的 name
    pub level: Vec<(String, Vec<String>)>,
    /// 英文 code 对应的中文名
    pub name_map: DashMap<String, String>,
    /// pdms中 site 和 zone name 对应的专业代码
    pub name_code_map: Vec<PbsMajorCode>,
}

/// pdms site 和 zone name 对应的专业代码
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PbsMajorCode {
    /// pdms site 的 name
    pub site_name: String,
    /// 专业代码
    pub site_code: String,
    /// site 下 zone name 对应的 专业代码
    pub zone_map: HashMap<String, String>,
}

/// 读取 专业分类 excel表 ，返回需要的值
#[cfg(feature = "excel")]
pub async fn get_room_level_from_excel_refactor() -> anyhow::Result<SscMajorCodeConfig> {
    let mut level: Vec<(String, Vec<String>)> = Vec::new();
    let mut name_map = DashMap::new();
    let mut pdms_zone_name_map = HashMap::new();
    let mut name_code_map = Vec::new();

    let mut workbook: Xlsx<_> = open_workbook("resource/专业分类.xlsx")?;
    dbg!("加载专业分类.xlsx 成功");
    let range = workbook.worksheet_range("Sheet2")?;
    dbg!("打开Sheet2成功");

    let mut iter = RangeDeserializerBuilder::new().from_range(&range)?;
    let mut b_first = true;
    let mut site_code = "".to_string();
    let mut site_chinese_name = "".to_string();
    let mut pdms_site_name = "".to_string();
    let mut zones = Vec::new();
    // let mut configs = Vec::new();
    let mut configs_sql = String::new();
    let mut index = 0;
    while let Some(result) = iter.next() {
        let config: PbsConfig = result?;
        configs_sql.push_str(&format!(
            "create pbs_config:{index} content {};",
            serde_json::to_string(&config)?
        ));
        // configs.push(config.clone());
        // site 的 name 、code 、att_type
        if config.code.is_some()
            && config.name.is_some()
            && config.att_type.is_some()
            && config.site_pdms_name.is_some()
        {
            let read_site_code = config.code.unwrap();
            let read_site_chinese_name = config.name.unwrap();
            let read_pdms_site_name = config.site_pdms_name.unwrap();
            // code != site_code 代表是下一个site的数据了 , b_first 防止第一个判断就是 != 会导致读取的数据错开，第一个site没值
            if read_pdms_site_name != pdms_site_name && !b_first {
                let code = PbsMajorCode {
                    site_name: pdms_site_name.clone(),
                    site_code: site_code.clone(),
                    zone_map: pdms_zone_name_map.clone(),
                };
                name_code_map.push(code);
                pdms_zone_name_map.clear();

                level.push((site_code, zones.clone()));
                zones.clear();
            }
            b_first = false;
            site_code = read_site_code.clone();
            site_chinese_name = read_site_chinese_name.clone();
            pdms_site_name = read_pdms_site_name.clone();
            // 存储专业编码对应的中文名称
            name_map.insert(read_site_code, site_chinese_name.clone());

            // 存放 site 下 zone 的专业代码
            if config.zone_name.is_some() && config.zone_code.is_some() {
                let read_zone_name = config.zone_name.unwrap();
                let read_zone_code = config.zone_code.unwrap();
                name_map.insert(read_zone_code.clone(), read_zone_name.clone());
                // 存放 pdms的site下 zone name 对应的 专业代码
                if config.zone_pdms_name.is_some() {
                    pdms_zone_name_map
                        .entry(config.zone_pdms_name.unwrap())
                        .or_insert(read_zone_code.clone());
                }
                zones.push(read_zone_code);
            }
        }

        index += 1;
    }

    SUL_DB.query(configs_sql).await?;

    Ok(SscMajorCodeConfig {
        level,
        name_map,
        name_code_map,
    })
}

#[derive(Debug)]
struct PBSRelate {
    pub in_id: RecordId,
    pub out_id: RecordId,
    pub order_num: u32,
}

impl PBSRelate {
    pub fn to_surreal_relate(self, table: &str) -> String {
        format!(
            "relate {}->{}:[{},{}]->{}",
            self.in_id.to_sql(),
            table,
            self.out_id.to_sql(),
            self.order_num,
            self.out_id.to_sql()
        )
    }
}

/// 同一个父节点下的子节点序号。边 id 是 `pbs_owner:[父, 序号]`：构件段逐个 ZONE、分 BRAN / EQUI / 支吊架三批
/// 往同一个「房间-专业」父节点下挂，各批各自从 0 编号会撞 id，撞了写库报错被吞，后来的子节点从树上掉下来。
#[derive(Default, Debug)]
pub struct PbsChildOrder(HashMap<String, u32>);

impl PbsChildOrder {
    /// 这个父节点下的下一个序号：从 0 起，跨批次不重复。
    pub fn next(&mut self, parent: &RecordId) -> u32 {
        let slot = self.0.entry(parent.to_sql()).or_insert(0);
        let order = *slot;
        *slot += 1;
        order
    }
}

/// PBS 生成函数里出了错只打印、不让这一段失败（各段照旧往下走）；另记一笔，编排方收尾时用
/// [`crate::take_pbs_write_errors`] 取走写进回执。
fn swallow_pbs_error(error: &anyhow::Error) {
    let error = format!("{error:#}");
    dbg!(&error);
    crate::note_pbs_write_errors("pbs", [error]);
}

pub static PBS_ROOT_ID: Lazy<RecordId> = Lazy::new(|| RecordId::new("pbs", "0"));
pub const PBS_STR: &'static str = "PBS";

/// 骨架表的一行：节点名、类型、父节点名。没有父节点的挂在虚根下。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PbsFixedRow {
    pub name: String,
    pub att_type: String,
    pub owner: Option<String>,
}

/// 骨架行 → 虚根、固定节点与 `pbs_owner` 边。边的序号按行的先后整张表连着排。
fn pbs_fixed_nodes(rows: Vec<PbsFixedRow>) -> (Vec<PbsElement>, Vec<String>) {
    let mut eles = Vec::new();
    let mut edge_results = Vec::new();
    let mut idx = 0;
    eles.push(PbsElement {
        id: PBS_ROOT_ID.clone(),
        name: "/*".to_string(),
        children_cnt: 1,
        ..Default::default()
    });
    for v in rows {
        let name = v.name;
        let name_hash = PbsElement::id(&name);
        let owner = if v.owner.is_some() {
            PbsElement::id(&v.owner.unwrap())
        } else {
            0
        };
        let cur: RecordId = RecordId::new("pbs", name_hash.to_string());
        let owner: RecordId = RecordId::new("pbs", owner.to_string());
        eles.push(PbsElement {
            id: cur.clone(),
            noun: Some(v.att_type),
            name,
            owner: owner.clone(),
            refno: None,
            children_cnt: 0,
        });

        edge_results.push(
            PBSRelate {
                in_id: cur.clone(),
                out_id: owner.clone(),
                order_num: idx,
            }
            .to_surreal_relate(&PBS_OWNER),
        );
        idx += 1;
    }
    (eles, edge_results)
}

/// 生成pbs固定节点
#[cfg(feature = "excel")]
pub async fn set_pbs_fixed_node(handles: &mut Vec<JoinHandle<()>>) -> anyhow::Result<()> {
    let mut workbook: Xlsx<_> = open_workbook("resource/ssc_level.xlsx")?;
    let range = workbook.worksheet_range("Sheet1")?;

    let mut iter = RangeDeserializerBuilder::new().from_range(&range)?;
    let mut rows = Vec::new();
    while let Some(result) = iter.next() {
        let v: SscLevel = result?;
        if v.is_valid() {
            rows.push(PbsFixedRow {
                name: v.name.unwrap(),
                att_type: v.att_type.unwrap(),
                owner: v.owner,
            });
        }
    }
    set_pbs_fixed_node_from(rows, handles).await
}

/// 按调用方给的骨架行生成固定节点，节点 id 与边的编号和 [`set_pbs_fixed_node`] 同一套。
pub async fn set_pbs_fixed_node_from(
    rows: Vec<PbsFixedRow>,
    _handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<()> {
    let (eles, edge_results) = pbs_fixed_nodes(rows);
    // 保存树节点
    // let task = tokio::task::spawn(async move {
    dbg!(&eles.len());
    if let Err(e) = insert_pe_into_table_with_chunks(&SUL_DB, &PBS_TABLE, eles).await {
        swallow_pbs_error(&e);
    }
    if let Err(e) = insert_relate_to_table(&SUL_DB, edge_results).await {
        swallow_pbs_error(&e);
    }
    // });
    // handles.push(task);
    Ok(())
}

struct PbsRoomNodeResult {
    pub rooms: HashMap<String, BTreeSet<String>>,
    pub sql: String,
    pub relate_sql: Vec<String>,
}

#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct PbsElement {
    pub id: RecordId,
    pub owner: RecordId,
    pub refno: Option<RefnoEnum>,
    pub name: String,
    pub noun: Option<String>,
    pub children_cnt: usize,
}
crate::impl_surreal_value_via_serde!(PbsElement);

impl Default for PbsElement {
    fn default() -> Self {
        Self {
            id: RecordId::new("pbs", "0"),
            owner: RecordId::new("pbs", "-1"),
            refno: None,
            name: String::default(),
            noun: None,
            children_cnt: 0,
        }
    }
}

impl PbsElement {
    #[inline]
    pub fn id(name: &str) -> u64 {
        hash_str(name)
    }

    pub fn gen_sur_json(&self) -> String {
        let mut json_string = serde_json::to_string_pretty(&serde_json::json!({
            "id": crate::rs_surreal::record_id_key_to_raw(&self.id.key),
            "owner": self.owner,
            "refno": self.refno,
            "name": self.name,
            "noun": self.noun,
            "children_cnt": self.children_cnt,
        }))
        .unwrap();
        json_string
    }

    pub fn root_ele() -> Self {
        Self {
            id: PBS_ROOT_ID.clone(),
            name: "/*".to_string(),
            children_cnt: 1,
            ..Default::default()
        }
    }
}

impl PdmsNodeTrait for PbsElement {
    #[inline]
    fn get_id(&self) -> Option<&RecordId> {
        Some(&self.id)
    }

    #[inline]
    fn get_name(&self) -> &str {
        self.name.as_str()
    }

    #[inline]
    fn get_children_count(&self) -> usize {
        self.children_cnt
    }
}

/// 房间号第二位是层位（`R512` → 5）。名字太短、第二位不是数字的不是房间（ARCH 站点 FN 区的 `F`、`W`、`FN`）。
fn room_level(name: &str) -> Option<u32> {
    name.get(1..2)?.parse().ok()
}

/// 生成房间节点，房间清单按 vendor 口径查（[`query_all_room_name`]）。返回实际建了节点的房间，房间专业段只给这些房间建专业节点。
pub async fn set_pbs_room_node(
    handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<HashMap<String, BTreeSet<RoomInfo>>> {
    let rooms = query_all_room_name().await?;
    set_pbs_room_node_from(rooms, handles).await
}

/// 按调用方给的房间清单（厂房 → 房间）生成房间节点，层位、房间码 id 与 [`set_pbs_room_node`] 同一套。
/// 返回实际建了节点的房间（名字里读不出层位的不建）。
pub async fn set_pbs_room_node_from(
    rooms: HashMap<String, BTreeSet<RoomInfo>>,
    handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<HashMap<String, BTreeSet<RoomInfo>>> {
    set_pbs_room_node_under(PBS_FACTORY_ANCHOR, rooms, handles).await
}

/// 厂房缺省挂在骨架里的这个节点下。
pub const PBS_FACTORY_ANCHOR: &str = "一号机组";

/// 同 [`set_pbs_room_node_from`]，厂房挂在骨架里叫 `anchor` 的节点下。
pub async fn set_pbs_room_node_under(
    anchor: &str,
    rooms: HashMap<String, BTreeSet<RoomInfo>>,
    _handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<HashMap<String, BTreeSet<RoomInfo>>> {
    let nodes = pbs_room_nodes(rooms, anchor);
    if let Err(e) = insert_pe_into_table_with_chunks(&SUL_DB, &PBS_TABLE, nodes.elements).await {
        swallow_pbs_error(&e);
    }
    if let Err(e) = insert_relate_to_table(&SUL_DB, nodes.relates).await {
        swallow_pbs_error(&e);
    }
    Ok(nodes.written)
}

/// 房间段要写的节点与 `pbs_owner` 边，以及实际建了节点的房间。
struct PbsRoomNodes {
    elements: Vec<PbsElement>,
    relates: Vec<String>,
    written: HashMap<String, BTreeSet<RoomInfo>>,
}

/// 房间清单 → 厂房、安装层位 / 安装分区、层位、房间节点与边。厂房挂在骨架里叫 `anchor` 的节点下。
fn pbs_room_nodes(rooms: HashMap<String, BTreeSet<RoomInfo>>, anchor: &str) -> PbsRoomNodes {
    let mut result = Vec::new();
    let mut relate_result = Vec::new();
    let mut name_set = HashSet::new();
    name_set.insert(anchor.to_string());
    let first_jizhu: RecordId = RecordId::new("pbs", PbsElement::id(anchor).to_string());
    let mut written = HashMap::new();
    // 厂房按名字排：序号进边 id，每次重建的兄弟顺序要一样
    let mut factories: Vec<_> = rooms.into_iter().collect();
    factories.sort_by(|a, b| a.0.cmp(&b.0));
    // 将项目中所有的房间，通过厂房 、 层位 、 房间号进行排列和存储
    for (factory_idx, (factory, room)) in factories.into_iter().enumerate() {
        let factory_hash = PbsElement::id(&factory).to_string();
        let factory_id: RecordId = RecordId::new("pbs", factory_hash);
        // 存放厂房
        result.push(PbsElement {
            id: factory_id.clone(),
            owner: first_jizhu.clone(),
            name: factory.clone(),
            ..Default::default()
        });
        relate_result.push(
            PBSRelate {
                in_id: factory_id.clone(),
                out_id: first_jizhu.clone(),
                order_num: factory_idx as u32,
            }
            .to_surreal_relate(&PBS_OWNER),
        );
        // 存放厂房下 安装层位 和 安装分区 两个固定节点
        let install_level = PbsElement::id(&format!("{}安装层位", factory)).to_string(); //将厂房放在一起hash，否则不同厂房的这两个节点会重复
        let install_area = PbsElement::id(&format!("{}安装分区", factory)).to_string();
        let install_level_id: RecordId = RecordId::new("pbs", install_level);
        let install_area_id: RecordId = RecordId::new("pbs", install_area);
        result.push(PbsElement {
            id: install_level_id.clone(),
            owner: factory_id.clone(),
            name: "安装层位".to_string(),
            ..Default::default()
        });
        relate_result.push(
            PBSRelate {
                in_id: install_level_id.clone(),
                out_id: factory_id.clone(),
                order_num: 0,
            }
            .to_surreal_relate(&PBS_OWNER),
        );
        result.push(PbsElement {
            id: install_area_id.clone(),
            owner: factory_id.clone(),
            name: "安装分区".to_string(),
            ..Default::default()
        });
        relate_result.push(
            PBSRelate {
                in_id: install_area_id.clone(),
                out_id: factory_id.clone(),
                order_num: 1,
            }
            .to_surreal_relate(&PBS_OWNER),
        );
        // 存放层位以及房间信息
        let mut level_map = HashSet::new();
        for (idx, r) in room.into_iter().enumerate() {
            let Some(level_num) = room_level(&r.name) else {
                continue;
            };
            let level = level_num.to_string();
            written
                .entry(factory.clone())
                .or_insert_with(BTreeSet::new)
                .insert(r.clone());
            // 将厂房和层位放在一起hash，单独的层位hash id会重复
            let level_hash = PbsElement::id(&format!("{}{}", factory, level)).to_string();
            let level_id: RecordId = RecordId::new("pbs", level_hash.clone());
            // 层位
            if !level_map.contains(&level) {
                result.push(PbsElement {
                    id: level_id.clone(),
                    owner: install_level_id.clone(),
                    name: format!("{}层", level),
                    ..Default::default()
                });
                relate_result.push(
                    PBSRelate {
                        in_id: level_id.clone(),
                        out_id: install_level_id.clone(),
                        order_num: level_num,
                    }
                    .to_surreal_relate(&PBS_OWNER),
                );
                level_map.insert(level);
            }
            // 房间：id 用房间码（与构件段的 `fn::room_code` 同口径），显示名仍是房间号
            let room_hash = PbsElement::id(&r.code).to_string();
            let room_id: RecordId = RecordId::new("pbs", room_hash);
            result.push(PbsElement {
                id: room_id.clone(),
                owner: level_id.clone(),
                name: r.name,
                refno: Some(r.refno),
                noun: Some("FRMW".to_string()),
                ..Default::default()
            });
            relate_result.push(
                PBSRelate {
                    in_id: room_id.clone(),
                    out_id: level_id.clone(),
                    order_num: idx as u32,
                }
                .to_surreal_relate(&PBS_OWNER),
            );
        }
    }
    PbsRoomNodes {
        elements: result,
        relates: relate_result,
        written,
    }
}

/// 一间房下要建的专业、子专业节点。专业分类表里一个专业码可以对应好几个 PDMS 站点（核岛水工 `W` 对应 14 个，
/// 子专业也跟着重复），而节点 id 只看「房间码 + 码」：按码各建一次，否则同一个专业节点在房间下挂 14 条边。
/// 子专业码全局只归第一次出现的专业（一个节点只有一个父）；序号按父节点接着排。回 `(专业码, 序号, [(子专业码, 序号)])`。
fn room_major_codes(level: &[(String, Vec<String>)]) -> Vec<(&str, u32, Vec<(&str, u32)>)> {
    let mut sites: Vec<(&str, u32, Vec<(&str, u32)>)> = Vec::new();
    let mut placed_zones = HashSet::new();
    for (site, zones) in level {
        let index = match sites.iter().position(|(code, _, _)| *code == site.as_str()) {
            Some(index) => index,
            None => {
                sites.push((site.as_str(), sites.len() as u32, Vec::new()));
                sites.len() - 1
            }
        };
        for zone in zones {
            if placed_zones.insert(zone.as_str()) {
                let children = &mut sites[index].2;
                children.push((zone.as_str(), children.len() as u32));
            }
        }
    }
    sites
}

/// 保存房间下的专业
#[cfg(feature = "excel")]
pub async fn set_pbs_room_major_node(
    rooms: &HashMap<String, BTreeSet<RoomInfo>>,
    handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<()> {
    // 获取 pdms site 和 zone 对应的专业代码
    let pdms_level = get_room_level_from_excel_refactor().await?;
    let names: HashMap<String, String> = pdms_level.name_map.into_iter().collect();
    set_pbs_room_major_node_from(rooms, &pdms_level.level, &names, handles).await
}

/// 按调用方给的专业、子专业生成房间下的专业节点：`level` 是（专业码, 它的子专业码），`names` 是码 → 显示名。
/// 节点 id 与边的编号和 [`set_pbs_room_major_node`] 同一套；`names` 里没有的码不建。
pub async fn set_pbs_room_major_node_from(
    rooms: &HashMap<String, BTreeSet<RoomInfo>>,
    level: &[(String, Vec<String>)],
    names: &HashMap<String, String>,
    _handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<()> {
    let (result, relate_result) = pbs_room_major_nodes(rooms, level, names);
    // 保存树节点
    // let task = tokio::task::spawn(async move {
    if let Err(e) = insert_pe_into_table_with_chunks(&SUL_DB, &PBS_TABLE, result).await {
        swallow_pbs_error(&e);
    }
    if let Err(e) = insert_relate_to_table(&SUL_DB, relate_result).await {
        swallow_pbs_error(&e);
    }
    // });
    // handles.push(task);
    Ok(())
}

/// 每间房下的专业、子专业节点与 `pbs_owner` 边。
fn pbs_room_major_nodes(
    rooms: &HashMap<String, BTreeSet<RoomInfo>>,
    level: &[(String, Vec<String>)],
    major_map: &HashMap<String, String>,
) -> (Vec<PbsElement>, Vec<String>) {
    let mut result = Vec::new();
    let mut relate_result = Vec::new();
    let layout = room_major_codes(level);
    for (_, room) in rooms {
        for r in room {
            // 用房间码算 id：构件段按 `hash(房间码 + 专业)` 找父节点
            let r = r.code.clone();
            let room_hash = PbsElement::id(&r).to_string();
            let room_id: RecordId = RecordId::new("pbs", room_hash);
            // site 下的专业
            for (site_name, site_order, zones) in &layout {
                let site_hash = PbsElement::id(&format!("{}{}", &r, site_name)).to_string();
                let site_id: RecordId = RecordId::new("pbs", site_hash);
                let Some(site_major) = major_map.get(*site_name) else {
                    continue;
                };
                result.push(PbsElement {
                    id: site_id.clone(),
                    owner: room_id.clone(),
                    name: site_major.to_string(),
                    ..Default::default()
                });
                relate_result.push(
                    PBSRelate {
                        in_id: site_id.clone(),
                        out_id: room_id.clone(),
                        order_num: *site_order,
                    }
                    .to_surreal_relate(&PBS_OWNER),
                );
                // 专业下的子专业
                for (zone, zone_order) in zones {
                    let zone_hash = PbsElement::id(&format!("{}{}", r, zone)).to_string(); // 避免不同专业下的子专业重复
                    let zone_id: RecordId = RecordId::new("pbs", zone_hash);
                    let Some(zone_major) = major_map.get(*zone) else {
                        continue;
                    };
                    result.push(PbsElement {
                        id: zone_id.clone(),
                        owner: site_id.clone(),
                        name: zone_major.to_string(),
                        ..Default::default()
                    });
                    relate_result.push(
                        PBSRelate {
                            in_id: zone_id.clone(),
                            out_id: site_id.clone(),
                            order_num: *zone_order,
                        }
                        .to_surreal_relate(&PBS_OWNER),
                    );
                }
            }
        }
    }
    (result, relate_result)
}

/// 获取所有赋过专业值的site
pub async fn query_all_site_with_major() -> anyhow::Result<Vec<PbsMajorValue>> {
    let mut response = SUL_DB
        .query("select * from pdms_major where noun == 'SITE';")
        .await?;
    let result: Vec<PbsMajorValue> = response.take(0)?;
    Ok(result)
}

/// 获取所有赋过专业值的zone
async fn query_all_zone_with_major() -> anyhow::Result<Vec<PbsMajorValue>> {
    let mut response = SUL_DB
        .query("select * from pdms_major where noun == 'ZONE';")
        .await?;
    let result: Vec<PbsMajorValue> = response.take(0)?;
    Ok(result)
}

/// 支架下面只有 STRU、不用找 REST 的子专业（缺省）。
pub const PBS_STRU_ONLY_ZONES: [&str; 3] = ["HVACSU", "ELEMSU", "ELELSU"];

/// 保存房间下节点所属的专业
pub async fn set_pbs_node(handles: &mut Vec<JoinHandle<()>>) -> anyhow::Result<()> {
    let stru_only: Vec<String> = PBS_STRU_ONLY_ZONES.iter().map(|code| code.to_string()).collect();
    set_pbs_node_with(&stru_only, handles).await
}

/// 同 [`set_pbs_node`]，「支架下面只有 STRU」的子专业由调用方给。
pub async fn set_pbs_node_with(
    stru_only: &[String],
    mut handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<()> {
    let zones = query_all_zone_with_major().await?;
    let len = zones.len();
    let mut orders = PbsChildOrder::default();
    // 查找zone下所有需要进行pbs计算的节点
    for (idx, zone) in zones.iter().enumerate() {
        println!(
            "正在处理 zone: {} ,目前第 {} 个,总共 {} 个",
            zone.id, idx, len
        );
        // if zone.id != RefU64::from_str("24383/68481").unwrap() { continue; };
        // 找到所有需要处理的节点
        // let nodes = query_ele_filter_deep_children(zone.id, vec!["BRAN".to_string(),
        //                                                          "EQUI".to_string(), "STRU".to_string(), "REST".to_string()]).await?;
        let zone_refno: RefnoEnum = zone.id.into();
        match query_filter_deep_children(zone_refno, &["BRAN"]).await {
            Ok(bran_refnos) => {
                // 处理bran
                if let Err(e) = set_pbs_bran_node(&bran_refnos, &zone, &mut orders, &mut handles).await {
                    swallow_pbs_error(&e);
                }
            }
            Err(e) => {
                swallow_pbs_error(&e);
            }
        }
        // 处理equi
        match query_filter_deep_children(zone_refno, &["EQUI"]).await {
            Ok(equi_refnos) => {
                // 处理equi
                if let Err(e) = set_pbs_equi_node(&equi_refnos, &zone, &mut orders, &mut handles).await {
                    swallow_pbs_error(&e);
                }
            }
            Err(e) => {
                swallow_pbs_error(&e);
            }
        }
        // 处理支吊架
        match query_filter_deep_children(zone_refno, &["STRU"]).await {
            Ok(stru_refnos) => match query_filter_deep_children(zone_refno, &["REST"]).await {
                Ok(rest_refnos) => {
                    if let Err(e) = set_pbs_supp_and_stru_node(
                        &stru_refnos,
                        &rest_refnos,
                        &zone,
                        stru_only,
                        &mut orders,
                        &mut handles,
                    )
                    .await
                    {
                        swallow_pbs_error(&e);
                    }
                }
                Err(e) => {
                    swallow_pbs_error(&e);
                }
            },
            Err(e) => {
                swallow_pbs_error(&e);
            }
        }
    }
    Ok(())
}

/// 保存房间下bran相关的节点
async fn set_pbs_bran_node(
    refnos: &[RefnoEnum],
    zone: &PbsMajorValue,
    orders: &mut PbsChildOrder,
    mut handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<()> {
    let mut result = Vec::new();
    let mut relate_result = Vec::new();
    // 查找bran相关的pdms树的数据
    let pdms_nodes = query_pbs_room_nodes(refnos).await?;
    for node in pdms_nodes.into_iter() {
        // 没有房间号的就跳过
        if node.room_code.is_none() {
            continue;
        };
        let room_code = node.room_code.clone().unwrap();
        let owner = PbsElement::id(&format!("{}{}", room_code, zone.major)).to_string();
        let owner_id: RecordId = RecordId::new("pbs", owner);
        result.push(PbsElement {
            id: node.id.refno().to_pbs_thing(),
            refno: Some(node.id.clone()),
            owner: owner_id.clone(),
            name: node.name.clone(),
            noun: Some(node.noun.clone()),
            ..Default::default()
        });
        relate_result.push(
            PBSRelate {
                in_id: node.id.refno().to_pbs_thing(),
                out_id: owner_id.clone(),
                order_num: orders.next(&owner_id),
            }
            .to_surreal_relate(&PBS_OWNER),
        );
        // 存放children
        for (child_idx, child) in node.children.into_iter().enumerate() {
            relate_result.push(
                PBSRelate {
                    in_id: child.id.clone(),
                    out_id: child.owner.clone(),
                    order_num: child_idx as u32,
                }
                .to_surreal_relate(&PBS_OWNER),
            );
            result.push(child);
        }
    }

    // let task = tokio::task::spawn(async move {
    if let Err(e) = insert_pe_into_table_with_chunks(&SUL_DB, &PBS_TABLE, result).await {
        swallow_pbs_error(&e);
    }
    if let Err(e) = insert_relate_to_table(&SUL_DB, relate_result).await {
        swallow_pbs_error(&e);
    }
    // });
    // handles.push(task);
    Ok(())
}

// /// 保存房间下equi相关的节点
async fn set_pbs_equi_node(
    refnos: &[RefnoEnum],
    zone: &PbsMajorValue,
    orders: &mut PbsChildOrder,
    mut handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<()> {
    let mut result = Vec::new();
    let mut relate_result = Vec::new();
    // 查找equi相关的pdms树的数据
    let pdms_nodes = query_pbs_room_nodes(refnos).await?;
    // 收集sube
    let mut subes = Vec::new();
    for node in &pdms_nodes {
        for child in &node.children {
            if child.noun.as_deref() != Some("SUBE") {
                continue;
            };
            if let Some(refno) = child.refno {
                subes.push(refno);
            }
        }
    }
    // 查询sube的children
    let sube_children = query_pbs_children_by_refnos(&subes).await?;
    // 将equi节点放到pbs中
    for node in pdms_nodes.into_iter() {
        // 没有房间号的就跳过
        if node.room_code.is_none() {
            continue;
        };
        let room_code = node.room_code.clone().unwrap();
        let owner = PbsElement::id(&format!("{}{}", room_code, zone.major)).to_string();
        let owner_id: RecordId = RecordId::new("pbs", owner);
        let node_id = node.id.refno().to_pbs_thing();
        result.push(PbsElement {
            id: node_id.clone(),
            refno: Some(node.id.clone()),
            owner: owner_id.clone(),
            name: node.name.clone(),
            noun: Some(node.noun.clone()),
            ..Default::default()
        });
        relate_result.push(
            PBSRelate {
                in_id: node_id,
                out_id: owner_id.clone(),
                order_num: orders.next(&owner_id),
            }
            .to_surreal_relate(&PBS_OWNER),
        );
        push_equi_children(node.children, &sube_children, &mut result, &mut relate_result);
    }
    // let task = tokio::task::spawn(async move {
    if let Err(e) = insert_pe_into_table_with_chunks(&SUL_DB, &PBS_TABLE, result).await {
        swallow_pbs_error(&e);
    }
    if let Err(e) = insert_relate_to_table(&SUL_DB, relate_result).await {
        swallow_pbs_error(&e);
    }
    // });
    // handles.push(task);
    Ok(())
}

/// EQUI 的子节点：每个一条父边、一个节点；SUBE 下面再挂它自己的子节点。
/// 没有子节点的 SUBE 也要写它自己：父边已经排进去了，节点不写就成了指向空节点的边。
fn push_equi_children(
    children: Vec<PbsElement>,
    sube_children: &HashMap<RefnoEnum, Vec<PbsElement>>,
    result: &mut Vec<PbsElement>,
    relate_result: &mut Vec<String>,
) {
    for (child_idx, child) in children.into_iter().enumerate() {
        relate_result.push(
            PBSRelate {
                in_id: child.id.clone(),
                out_id: child.owner.clone(),
                order_num: child_idx as u32,
            }
            .to_surreal_relate(&PBS_OWNER),
        );
        // 将sube的children放到pbs中的sube下
        if child.noun.as_deref() == Some("SUBE")
            && let Some(refno) = child.refno
            && let Some(sube_children) = sube_children.get(&refno)
        {
            for (sube_idx, sube) in sube_children.iter().enumerate() {
                result.push(sube.clone());
                relate_result.push(
                    PBSRelate {
                        in_id: sube.id.clone(),
                        out_id: sube.owner.clone(),
                        order_num: sube_idx as u32,
                    }
                    .to_surreal_relate(&PBS_OWNER),
                );
            }
        }
        result.push(child);
    }
}

/// 保存房间下supp相关的节点
async fn set_pbs_supp_and_stru_node(
    stru_refnos: &[RefnoEnum],
    rest_refnos: &[RefnoEnum],
    zone: &PbsMajorValue,
    stru_only: &[String],
    orders: &mut PbsChildOrder,
    mut handles: &mut Vec<JoinHandle<()>>,
) -> anyhow::Result<()> {
    let mut result = Vec::new();
    let mut relate_result = Vec::new();
    // 这几个支架下面只有STRU，不需要找REST
    if stru_only.contains(&zone.major) {
        let pdms_nodes = query_pbs_room_nodes(stru_refnos).await?;
        // 收集 FRMW
        let mut frmws = Vec::new();
        for node in &pdms_nodes {
            for child in &node.children {
                if child.noun.as_deref() != Some("FRMW") {
                    continue;
                };
                if let Some(refno) = child.refno {
                    frmws.push(refno);
                }
            }
        }
        // 查询 FRMW 和 HANG的children
        let frmw_pbs_children_map = query_pbs_children_by_refnos(&frmws).await?;
        for node in pdms_nodes.iter() {
            if node.room_code.is_none() {
                continue;
            };
            let room_code = node.room_code.clone().unwrap();
            let owner = PbsElement::id(&format!("{}{}", room_code, zone.major)).to_string();
            let owner_id: RecordId = RecordId::new("pbs", owner);
            let node_id = node.id.refno().to_pbs_thing();
            // 存放 STRU
            result.push(PbsElement {
                id: node.id.refno().to_pbs_thing(),
                refno: Some(node.id.clone()),
                owner: owner_id.clone(),
                name: node.name.clone(),
                noun: Some(node.noun.clone()),
                ..Default::default()
            });
            relate_result.push(
                PBSRelate {
                    in_id: node.id.refno().to_pbs_thing(),
                    out_id: owner_id.clone(),
                    order_num: orders.next(&owner_id),
                }
                .to_surreal_relate(&PBS_OWNER),
            );
            // 存放children
            for (child_idx, child) in node.children.iter().enumerate() {
                result.push(child.clone());
                relate_result.push(
                    PBSRelate {
                        in_id: child.id.clone(),
                        out_id: node_id.clone(),
                        order_num: child_idx as u32,
                    }
                    .to_surreal_relate(&PBS_OWNER),
                );
                // 将FRMW的children放到pbs中的sube下
                if child.noun.as_deref() == Some("FRMW")
                    && let Some(refno) = child.refno
                {
                    let Some(children) = frmw_pbs_children_map.get(&refno) else {
                        continue;
                    };
                    for (supp_idx, frmw) in children.iter().enumerate() {
                        result.push(frmw.clone());
                        relate_result.push(
                            PBSRelate {
                                in_id: frmw.id.clone(),
                                out_id: frmw.owner.clone(),
                                order_num: supp_idx as u32,
                            }
                            .to_surreal_relate(&PBS_OWNER),
                        );
                    }
                }
            }
        }
    } else {
        let mut refnos = stru_refnos.to_vec();
        refnos.extend(rest_refnos);
        let pdms_nodes = query_pbs_room_nodes(&refnos).await?;
        // 支吊架 pbs结构需要在REST和STRU上面加一层房间号 + 流水号的固定节点
        let mut supp_owner_map = HashSet::new();
        // 收集 FRMW 和 HANG
        let mut hangs = Vec::new();
        for node in &pdms_nodes {
            for child in &node.children {
                if child.noun.as_deref() != Some("FRMW") && child.noun.as_deref() != Some("HANG") {
                    continue;
                };
                if let Some(refno) = child.refno {
                    hangs.push(refno);
                }
            }
        }
        // 查询 FRMW 和 HANG的children
        let hang_children = query_pbs_children_by_refnos(&hangs).await?;
        for supp in pdms_nodes.iter() {
            // if supp.id != RefU64::from_str("24383/69071").unwrap() {
            //     continue;
            // }
            if supp.room_code.is_none() {
                continue;
            };
            let room_code = supp.room_code.clone().unwrap();
            // let supp_fixed_name_split = supp.name[1..]
            //     .to_string()
            //     .split("/")
            //     .map(|x| x.to_string())
            //     .collect::<Vec<_>>();
            // let Some(supp_fixed_name) = supp_fixed_name_split.last() else {
            //     continue;
            // };

            let Some(supp_fixed_name) = find_supp_fix_room_code(&supp.name) else {
                continue;
            };
            let fixed_hash = PbsElement::id(&supp_fixed_name[0]);
            let node_id: RecordId = RecordId::new("pbs", fixed_hash.to_string());
            let owner = PbsElement::id(&format!("{}{}", room_code, zone.major)).to_string();
            let owner_id: RecordId = RecordId::new("pbs", owner);
            // 存放固定节点
            if !supp_owner_map.contains(&fixed_hash) {
                result.push(PbsElement {
                    id: node_id.clone(),
                    owner: owner_id.clone(),
                    name: supp_fixed_name[0].to_string(),
                    ..Default::default()
                });
                relate_result.push(
                    PBSRelate {
                        in_id: node_id.clone(),
                        out_id: owner_id.clone(),
                        order_num: orders.next(&owner_id),
                    }
                    .to_surreal_relate(&PBS_OWNER),
                );
                supp_owner_map.insert(fixed_hash);
            }
            // 存放 STRU/REST
            let cur_id = supp.id.refno().to_pbs_thing();
            result.push(PbsElement {
                id: cur_id.clone(),
                owner: node_id.clone(),
                name: supp.noun.clone(),
                noun: Some(supp.noun.clone()),
                refno: Some(supp.id),
                ..Default::default()
            });
            relate_result.push(
                PBSRelate {
                    in_id: cur_id.clone(),
                    out_id: node_id.clone(),
                    order_num: orders.next(&node_id),
                }
                .to_surreal_relate(&PBS_OWNER),
            );
            // 存放children
            for (child_idx, child) in supp.children.iter().enumerate() {
                result.push(child.clone());
                relate_result.push(
                    PBSRelate {
                        in_id: child.id.clone(),
                        out_id: child.owner.clone(),
                        order_num: child_idx as u32,
                    }
                    .to_surreal_relate(&PBS_OWNER),
                );
                // 将FRMW/HANG的children放到pbs中的sube下
                if child.noun.as_deref() == Some("FRMW") || child.noun.as_deref() == Some("HANG") {
                    if let Some(refno) = child.refno {
                        let Some(children) = hang_children.get(&refno) else {
                            continue;
                        };
                        for (supp_idx, supp) in children.iter().enumerate() {
                            result.push(supp.clone());
                            relate_result.push(
                                PBSRelate {
                                    in_id: supp.id.clone(),
                                    out_id: supp.owner.clone(),
                                    order_num: supp_idx as u32,
                                }
                                .to_surreal_relate(&PBS_OWNER),
                            );
                        }
                    }
                }
            }
        }
    }
    // let task = tokio::task::spawn(async move {
    if let Err(e) = insert_pe_into_table_with_chunks(&SUL_DB, &PBS_TABLE, result).await {
        swallow_pbs_error(&e);
    }
    if let Err(e) = insert_relate_to_table(&SUL_DB, relate_result).await {
        swallow_pbs_error(&e);
    }
    // });
    // handles.push(task);
    Ok(())
}

/// pbs下重新划分的pdms树节点，bran equi等
#[serde_as]
#[derive(Debug, Serialize, Deserialize)]
struct PBSRoomNode {
    pub id: RefnoEnum,
    pub name: String,
    pub noun: String,
    pub room_code: Option<String>,
    pub children: Vec<PbsElement>,
}
crate::impl_surreal_value_via_serde!(PBSRoomNode);

/// 查找pbs需要的pdms的节点以及房间号
async fn query_pbs_room_nodes(refnos: &[RefnoEnum]) -> anyhow::Result<Vec<PBSRoomNode>> {
    if refnos.is_empty() {
        return Ok(vec![]);
    };
    let refnos = refnos.into_iter().map(|refno| refno.to_pe_key()).join(",");
    let sql = format!(
        r#"
        select type::record('pbs',record::id(id)) as id,name,noun,fn::room_code(id)[0] as room_code,
            (select fn::default_name(id) as name, noun, refno, type::record('pbs',record::id(id)) as id, type::record('pbs',record::id(owner)) as owner,
            array::len(<-pe_owner) as children_cnt from (select value in from <-pe_owner)
            ) as children
            from [{}]
        "#,
        refnos
    );
    let mut response = SUL_DB.query(&sql).await?;
    match response.take::<Vec<PBSRoomNode>>(0) {
        Ok(r) => {
            return Ok(r);
        }
        Err(e) => {
            dbg!(sql);
            dbg!(&e);
            crate::note_pbs_write_errors("query_pbs_room_nodes", [e.to_string()]);
        }
    }
    Ok(vec![])
}

/// 查询多个参考号的children
async fn query_pbs_children_by_refnos(
    refnos: &[RefnoEnum],
) -> anyhow::Result<HashMap<RefnoEnum, Vec<PbsElement>>> {
    if refnos.is_empty() {
        return Ok(HashMap::default());
    };
    let mut map = HashMap::new();
    let pes = refnos.into_iter().map(|refno| refno.to_pe_key()).join(",");
    let sql = format!(
        r#"select fn::default_name(id) as name, noun, refno, type::record('pbs',record::id(id)) as id, type::record('pbs',record::id(owner)) as owner, array::len(<-pe_owner) as children_cnt  from array::flatten(select value in from [{}]<-pe_owner)"#,
        pes
    );
    let mut response = SUL_DB.query(sql).await?;
    let result: Vec<PbsElement> = response.take(0)?;
    for r in result {
        map.entry(r.owner.clone().into())
            .or_insert_with(Vec::new)
            .push(r);
    }
    Ok(map)
}

/// 接受保存数据库请求并执行操作
pub async fn execute_save_pbs(rx: mpsc::Receiver<SaveDatabaseChannelMsg>) -> anyhow::Result<()> {
    // let mut handles = vec![];
    for msg in rx {
        // let task = tokio::task::spawn(async move {
        match msg {
            // 保存table数据
            SaveDatabaseChannelMsg::InsertSql(table_name, sql) => {
                if let Err(e) = insert_into_table(&SUL_DB, &table_name, &sql).await {
                    swallow_pbs_error(&e);
                }
            }
            SaveDatabaseChannelMsg::InsertPbsElements(table, eles) => {
                let json = eles.iter().map(|x| x.gen_sur_json()).join(",");
                SUL_DB
                    .query(format!("insert ignore into {} [{}];", table, json))
                    .await
                    .unwrap();
            }
            // 保存 relate
            SaveDatabaseChannelMsg::InsertRelateSql(relate_sql) => {
                if let Err(e) = insert_relate_to_table(&SUL_DB, relate_sql).await {
                    swallow_pbs_error(&e);
                }
            }
            SaveDatabaseChannelMsg::Quit => {
                continue;
            }
        }
        // });
        // handles.push(task);
    }
    // futures::future::join_all(handles).await;
    Ok(())
}

/// 找到支吊架名称中的房间号 + 流水号
pub fn find_supp_fix_room_code(name: &str) -> Option<[String; 2]> {
    let re = Regex::new(r"([A-Z]\d{3})\.(\d{3})").unwrap();
    match re.captures(name) {
        Some(mat) => {
            let part1 = mat.get(1).map_or("", |m| m.as_str()).to_string();
            let part2 = mat.get(2).map_or("", |m| m.as_str()).to_string();
            Some([part1, part2])
        }
        None => None,
    }
}

#[cfg(all(test, feature = "excel"))]
#[tokio::test]
async fn test_set_pbs_fixed_node() -> anyhow::Result<()> {
    let aios_mgr = AiosDBMgr::init_from_db_option().await?;
    set_pdms_major_code(&aios_mgr).await?;
    let mut handles = vec![];
    set_pbs_fixed_node(&mut handles).await?;
    let rooms = set_pbs_room_node(&mut handles).await?;
    set_pbs_room_major_node(&rooms, &mut handles).await?;
    set_pbs_node(&mut handles).await?;
    futures::future::join_all(handles).await;
    Ok(())
}

#[tokio::test]
async fn test_set_pdms_major_code() -> anyhow::Result<()> {
    let aios_mgr = AiosDBMgr::init_from_db_option().await?;

    Ok(())
}

#[tokio::test]
async fn test_set_pbs_room_node() -> anyhow::Result<()> {
    AiosDBMgr::init_from_db_option().await?;
    // set_pbs_node().await?;
    Ok(())
}

#[test]
fn test_find_supp_fix_room_code() {
    dbg!(find_supp_fix_room_code("/R710.226"));
}

#[test]
fn room_major_codes_place_each_code_once() {
    let level = [
        ("T", vec!["PIPEP", "PIPESU"]),
        ("W", vec!["WATRP", "WATRE"]),
        ("W", vec!["WATRP", "WATRSU"]),
        ("I", vec!["PIPEP", "INSTE"]),
    ]
    .map(|(site, zones)| (site.to_string(), zones.into_iter().map(str::to_string).collect::<Vec<_>>()));
    assert_eq!(
        room_major_codes(&level),
        vec![
            ("T", 0, vec![("PIPEP", 0), ("PIPESU", 1)]),
            ("W", 1, vec![("WATRP", 0), ("WATRE", 1), ("WATRSU", 2)]),
            ("I", 2, vec![("INSTE", 0)]),
        ],
        "同一专业码合成一个节点，子专业接着编号；子专业码只归第一次出现的专业"
    );
}

#[test]
fn room_level_reads_the_second_char_and_skips_non_rooms() {
    assert_eq!(room_level("R512"), Some(5));
    assert_eq!(room_level("R0144"), Some(0));
    for not_a_room in ["F", "W", "FN", "", "层"] {
        assert_eq!(room_level(not_a_room), None, "{not_a_room:?}");
    }
}

#[test]
fn pbs_room_nodes_follow_the_given_room_list() {
    let room = |name: &str, refno: &str, code: &str| RoomInfo {
        name: name.to_string(),
        refno: RefnoEnum::from(refno),
        code: code.to_string(),
    };
    let pbs = |name: &str| -> RecordId { RecordId::new("pbs", PbsElement::id(name).to_string()) };
    // 1LR 不在 ARCH 站点下，vendor 自己查不到；清单给了就建
    let rooms = HashMap::from([
        (
            "1RX".to_string(),
            BTreeSet::from([room("R162", "24381_1001", "1RX-R162"), room("FN", "24381_1002", "1RX-FN")]),
        ),
        ("1LR".to_string(), BTreeSet::from([room("L509", "24381_5112", "1LR-L509")])),
    ]);
    let nodes = pbs_room_nodes(rooms, PBS_FACTORY_ANCHOR);

    let r162 = nodes.elements.iter().find(|e| e.id == pbs("1RX-R162")).expect("房间节点 id 用房间码");
    assert_eq!(
        (r162.owner.clone(), r162.name.as_str()),
        (pbs("1RX1"), "R162"),
        "挂在「厂房 + 层位」下，显示房间号"
    );
    assert_eq!(r162.refno, Some(RefnoEnum::from("24381_1001")));
    let l509 = nodes.elements.iter().find(|e| e.id == pbs("1LR-L509")).expect("清单里的房间都建");
    assert_eq!(l509.owner, pbs("1LR5"));
    assert!(
        nodes.elements.iter().any(|e| e.id == pbs("1LR") && e.owner == pbs("一号机组")),
        "厂房挂在一号机组下"
    );
    assert!(nodes.elements.iter().all(|e| e.id != pbs("1RX-FN")), "读不出层位的不建");
    let written = |factory: &str| nodes.written[factory].iter().map(|r| r.name.as_str()).collect::<Vec<_>>();
    assert_eq!((written("1RX"), written("1LR")), (vec!["R162"], vec!["L509"]), "只返回建了节点的房间");
    assert_eq!(nodes.relates.len(), nodes.elements.len(), "每个节点一条父边");
}

#[test]
fn pbs_factories_are_numbered_by_name() {
    let pbs = |name: &str| -> RecordId { RecordId::new("pbs", PbsElement::id(name).to_string()) };
    let factories = ["9AB", "1RX", "2RX", "1LR", "3RX", "2LR"];
    let rooms: HashMap<String, BTreeSet<RoomInfo>> = factories
        .iter()
        .map(|factory| {
            let room = RoomInfo {
                name: "R101".to_string(),
                refno: RefnoEnum::from("24381_1"),
                code: format!("{factory}-R101"),
            };
            (factory.to_string(), BTreeSet::from([room]))
        })
        .collect();
    let nodes = pbs_room_nodes(rooms, PBS_FACTORY_ANCHOR);
    let jizhu = pbs("一号机组");
    let mut sorted = factories.to_vec();
    sorted.sort();
    for (idx, factory) in sorted.iter().enumerate() {
        let edge = format!("relate {}->{}:[{},{}]->{}", pbs(factory).to_sql(), PBS_OWNER, jizhu.to_sql(), idx, jizhu.to_sql());
        assert!(nodes.relates.contains(&edge), "厂房按名字编号：{edge}");
    }
}

#[test]
fn pbs_room_nodes_hang_factories_under_the_given_anchor() {
    let pbs = |name: &str| -> RecordId { RecordId::new("pbs", PbsElement::id(name).to_string()) };
    let rooms = HashMap::from([(
        "1RX".to_string(),
        BTreeSet::from([RoomInfo {
            name: "R162".to_string(),
            refno: RefnoEnum::from("24381_1001"),
            code: "1RX-R162".to_string(),
        }]),
    )]);
    let nodes = pbs_room_nodes(rooms, "二号机组");
    let factory = nodes.elements.iter().find(|e| e.id == pbs("1RX")).expect("厂房节点");
    assert_eq!(factory.owner, pbs("二号机组"), "厂房挂在调用方给的节点下");
    let anchor = pbs("二号机组").to_sql();
    let edge = format!("relate {}->{}:[{},0]->{}", pbs("1RX").to_sql(), PBS_OWNER, anchor, anchor);
    assert!(nodes.relates.contains(&edge), "父边也指向它：{edge}");
    assert!(
        nodes.elements.iter().all(|e| e.owner != pbs(PBS_FACTORY_ANCHOR)),
        "不再挂到缺省的一号机组下"
    );
}

#[test]
fn pbs_fixed_nodes_follow_the_given_rows() {
    let pbs = |name: &str| -> RecordId { RecordId::new("pbs", PbsElement::id(name).to_string()) };
    let row = |name: &str, owner: Option<&str>| PbsFixedRow {
        name: name.to_string(),
        att_type: "SSC".to_string(),
        owner: owner.map(str::to_string),
    };
    let (elements, relates) = pbs_fixed_nodes(vec![
        row("总图", None),
        row("安装厂房", Some("总图")),
        row("NI", Some("安装厂房")),
    ]);

    let root: RecordId = PBS_ROOT_ID.clone();
    let names: Vec<&str> = elements.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["/*", "总图", "安装厂房", "NI"], "虚根在最前，后面按行的先后");
    assert_eq!(elements[0].id, root);
    assert_eq!(
        (elements[1].id.clone(), elements[1].owner.clone()),
        (pbs("总图"), root.clone()),
        "没有父节点的挂在虚根下"
    );
    assert_eq!(
        (elements[3].id.clone(), elements[3].owner.clone()),
        (pbs("NI"), pbs("安装厂房")),
        "节点 id 是名字的哈希，父节点按名字找"
    );
    assert_eq!(elements[3].noun.as_deref(), Some("SSC"));
    let edge = |child: &RecordId, parent: &RecordId, order: u32| {
        format!("relate {}->{}:[{},{}]->{}", child.to_sql(), PBS_OWNER, parent.to_sql(), order, parent.to_sql())
    };
    assert_eq!(
        relates,
        [
            edge(&pbs("总图"), &root, 0),
            edge(&pbs("安装厂房"), &pbs("总图"), 1),
            edge(&pbs("NI"), &pbs("安装厂房"), 2),
        ],
        "边的序号整张表连着排"
    );
}

#[test]
fn pbs_room_major_nodes_follow_the_given_codes_and_names() {
    let pbs = |name: &str| -> RecordId { RecordId::new("pbs", PbsElement::id(name).to_string()) };
    let rooms = HashMap::from([(
        "1RX".to_string(),
        BTreeSet::from([RoomInfo {
            name: "R162".to_string(),
            refno: RefnoEnum::from("24381_1001"),
            code: "1RX-R162".to_string(),
        }]),
    )]);
    let level = [
        ("T", vec!["PIPEP"]),
        ("W", vec!["WATRP"]),
        ("W", vec!["WATRSU", "NONAME"]),
        ("X", vec!["XZONE"]),
    ]
    .map(|(site, zones)| (site.to_string(), zones.into_iter().map(str::to_string).collect::<Vec<_>>()));
    let names: HashMap<String, String> = [
        ("T", "工艺布置专业"),
        ("PIPEP", "工艺管道"),
        ("W", "核岛水工"),
        ("WATRP", "水工管道"),
        ("WATRSU", "水工支架"),
        ("XZONE", "专业没有名字的子专业"),
    ]
    .into_iter()
    .map(|(code, name)| (code.to_string(), name.to_string()))
    .collect();
    let (elements, relates) = pbs_room_major_nodes(&rooms, &level, &names);

    let found = |id: RecordId| elements.iter().find(|e| e.id == id).map(|e| (e.owner.clone(), e.name.clone()));
    assert_eq!(
        found(pbs("1RX-R162T")),
        Some((pbs("1RX-R162"), "工艺布置专业".to_string())),
        "专业节点 id 是「房间码 + 专业码」，挂在房间下，显示名取调用方给的"
    );
    assert_eq!(
        found(pbs("1RX-R162WATRSU")),
        Some((pbs("1RX-R162W"), "水工支架".to_string())),
        "同一个专业码的几组合成一个专业"
    );
    assert_eq!(found(pbs("1RX-R162NONAME")), None, "没有显示名的子专业不建");
    assert_eq!(found(pbs("1RX-R162X")), None, "没有显示名的专业不建");
    assert_eq!(found(pbs("1RX-R162XZONE")), None, "专业不建，它下面的子专业也不建");
    assert_eq!(elements.len(), 5, "T、PIPEP、W、WATRP、WATRSU");
    assert_eq!(relates.len(), elements.len(), "每个节点一条父边");
    let room = pbs("1RX-R162").to_sql();
    let edge = format!("relate {}->{}:[{},1]->{}", pbs("1RX-R162W").to_sql(), PBS_OWNER, room, room);
    assert!(relates.contains(&edge), "专业按第一次出现的先后编号：{edge}");
}

#[test]
fn equi_children_keep_a_sube_that_has_no_children() {
    let pbs = |id: &str| -> RecordId { RecordId::new("pbs", id.to_string()) };
    let element = |id: &str, owner: &str, noun: &str| PbsElement {
        id: pbs(id),
        owner: pbs(owner),
        refno: Some(RefnoEnum::from(id)),
        name: id.to_string(),
        noun: Some(noun.to_string()),
        ..Default::default()
    };
    let children = vec![
        element("24381_2", "24381_1", "NOZZ"),
        element("24381_3", "24381_1", "SUBE"),
        element("24381_5", "24381_1", "SUBE"),
    ];
    let sube_children = HashMap::from([(RefnoEnum::from("24381_3"), vec![element("24381_4", "24381_3", "CYLI")])]);
    let (mut result, mut relates) = (Vec::new(), Vec::new());
    push_equi_children(children, &sube_children, &mut result, &mut relates);
    let ids: Vec<String> = result.iter().map(|e| crate::rs_surreal::record_id_key_to_raw(&e.id.key)).collect();
    assert_eq!(ids, ["24381_2", "24381_4", "24381_3", "24381_5"], "没有子节点的 SUBE（24381_5）也写节点");
    assert_eq!(relates.len(), result.len(), "每个节点一条父边，没有指向空节点的边");
}

#[test]
fn pbs_write_errors_count_every_error_and_keep_the_first_few() {
    let mut errors = crate::PbsWriteErrors::default();
    errors.note("pbs", ["第一条".to_string(), "第二条".to_string()]);
    errors.note("relate", (3..=8).map(|n| format!("第 {n} 条")));
    assert_eq!(errors.count, 8, "每一条都计数");
    assert_eq!(
        errors.samples,
        ["pbs: 第一条", "pbs: 第二条", "relate: 第 3 条", "relate: 第 4 条", "relate: 第 5 条"],
        "原文只留最先的几条，带着当时在做什么"
    );
    errors.note("pbs", Vec::<String>::new());
    assert_eq!(errors.count, 8, "没有错误不计");
}

#[test]
fn pbs_child_order_never_repeats_under_one_parent() {
    let room_pipe: RecordId = RecordId::new("pbs", "1");
    let room_hvac: RecordId = RecordId::new("pbs", "2");
    let mut orders = PbsChildOrder::default();
    // 两个 ZONE 的 BRAN、再一台 EQUI 挂到同一个「房间-专业」下：序号接着排；另一个父节点从 0 起
    let taken = [
        orders.next(&room_pipe),
        orders.next(&room_pipe),
        orders.next(&room_hvac),
        orders.next(&room_pipe),
    ];
    assert_eq!(taken, [0, 1, 0, 2]);
}
