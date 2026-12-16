//! SurrealDB 4.0.2 兼容专项测试（core-compat 评估分支，2026-12-16）。
//!
//! - 不带 `#[ignore]` 的用例跑在 kv-mem（`mem://`）上：Schema 重复安装幂等、Record ID 复杂键往返、
//!   多语句 / 事务结果下标。
//! - `compat402_server_*` 需要真实服务端，默认 `#[ignore]`，用 `--ignored` 运行；连接参数只从环境变量读
//!   （`S4A_SURREAL_URL` / `S4A_SURREAL_USER` / `S4A_SURREAL_PASS`，由评估目录的 with_surreal.py 注入，不进仓库）。
//!   `init_test_surreal` 路径另需 `DB_OPTION_FILE`；断线恢复另需 `S4A_RECONNECT_MARKER`（reconnect_check.py 驱动）。

use super::function::{
    check_surreal_schema_on, define_common_functions, define_common_functions_on,
    init_surreal_schema_on, RoomCodeVariant, SchemaCheckStatus, SchemaInitOptions,
};
use super::{record_id_key_to_raw, record_id_to_sql, SurlValue};
use crate::{RefU64, RefnoEnum};
use std::time::{Duration, Instant};
use surrealdb::engine::any::Any;
use surrealdb::opt::auth::Root;
use surrealdb::types::{RecordId, RecordIdKey};
use surrealdb::Surreal;

struct ServerCfg {
    url: String,
    user: String,
    cred: String,
}

fn server_cfg() -> Option<ServerCfg> {
    Some(ServerCfg {
        url: std::env::var("S4A_SURREAL_URL").ok()?,
        user: std::env::var("S4A_SURREAL_USER").ok()?,
        cred: std::env::var("S4A_SURREAL_PASS").ok()?,
    })
}

fn root_of(cfg: &ServerCfg) -> Root {
    match (cfg.user.clone(), cfg.cred.clone()) {
        (username, password) => Root { username, password },
    }
}

fn uniq(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("{prefix}_{}_{}", std::process::id(), nanos % 1_000_000_000)
}

async fn mem_any(ns: &str, db: &str) -> Surreal<Any> {
    let s = surrealdb::engine::any::connect("mem://").await.expect("mem://");
    super::ensure_surreal_version(&s).await.expect("SurrealDB 4.0.2");
    s.use_ns(ns).use_db(db).await.expect("use ns/db");
    s
}

/// 与 core 连接函数一致：ast_payload 配置、容量 1000、先 Root 登录再 use。
async fn server_any(cfg: &ServerCfg, ns: &str, db: &str) -> Surreal<Any> {
    let s: Surreal<Any> = Surreal::init();
    s.connect((cfg.url.as_str(), surrealdb::opt::Config::default().ast_payload()))
        .with_capacity(1000)
        .await
        .expect("connect");
    super::ensure_surreal_version(&s).await.expect("SurrealDB 4.0.2");
    s.signin(root_of(cfg)).await.expect("signin");
    s.use_ns(ns).use_db(db).await.expect("use ns/db");
    s
}

fn strip_volatile(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            m.retain(|k, _| !k.ends_with("updated_at"));
            for (_, x) in m.iter_mut() {
                strip_volatile(x);
            }
        }
        serde_json::Value::Array(a) => {
            for x in a.iter_mut() {
                strip_volatile(x);
            }
        }
        _ => {}
    }
}

async fn take_json(db: &Surreal<Any>, sql: &str) -> serde_json::Value {
    let mut r = db
        .query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .check()
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    let v: SurlValue = r.take(0).unwrap_or_else(|e| panic!("{sql}: {e}"));
    v.into_json_value()
}

/// `INFO FOR DB` + 逐表 `INFO FOR TABLE` + `storage_version:current`（去掉 *updated_at 时间戳）。
async fn schema_snapshot(db: &Surreal<Any>) -> serde_json::Value {
    let info = take_json(db, "INFO FOR DB;").await;
    let mut tables: Vec<String> = info
        .get("tables")
        .and_then(|t| t.as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    tables.sort();
    let mut per_table = serde_json::Map::new();
    for t in &tables {
        let v = take_json(db, &format!("INFO FOR TABLE `{}`;", t.replace('`', "\\`"))).await;
        per_table.insert(t.clone(), v);
    }
    let sv = take_json(db, "SELECT * FROM ONLY storage_version:current;").await;
    let mut snap = serde_json::json!({ "db": info, "tables": per_table, "storage_version": sv });
    strip_volatile(&mut snap);
    snap
}

async fn data_counts(db: &Surreal<Any>) -> serde_json::Value {
    take_json(
        db,
        "RETURN [array::len((SELECT VALUE id FROM pe)), array::len((SELECT VALUE id FROM pe_owner)), \
         array::len((SELECT VALUE id FROM tree_idx)), array::len((SELECT VALUE id FROM WORL))];",
    )
    .await
}

/// 只往 schema 已声明的表里写，避免自动建表改变 `INFO FOR DB`。
async fn seed_declared_tables(db: &Surreal<Any>) {
    let site = RefU64::from_two_nums(24381, 10).0 as i64;
    let zone = RefU64::from_two_nums(24381, 20).0 as i64;
    db.query(format!(
        "CREATE dbnum_watermark:7997 SET dbnum = 7997, db_type = 'DESI', applied_sesno = 10, sesno = 10;\
         CREATE tree_idx_state:7997 SET sesno = 10, layout = 2, rows = 2;\
         CREATE WORL:⟨24381_0⟩ SET TYPE = 'WORL', REFNO = pe:⟨24381_0⟩;\
         CREATE pe:⟨24381_0⟩ SET dbnum = 7997, noun = 'WORL', refno = WORL:⟨24381_0⟩, deleted = false;\
         CREATE pe:⟨24381_10⟩ SET dbnum = 7997, noun = 'SITE', name = '/S1', owner = pe:⟨24381_0⟩, deleted = false;\
         CREATE pe:⟨24381_20⟩ SET dbnum = 7997, noun = 'ZONE', name = '/Z1', owner = pe:⟨24381_10⟩, deleted = false;\
         RELATE pe:⟨24381_10⟩->pe_owner->pe:⟨24381_0⟩;\
         RELATE pe:⟨24381_20⟩->pe_owner->pe:⟨24381_10⟩;\
         CREATE tree_idx:[7997, {site}] SET target = pe:⟨24381_10⟩, noun = 'SITE';\
         CREATE tree_idx:[7997, {site}, {zone}] SET target = pe:⟨24381_20⟩, noun = 'ZONE';"
    ))
    .await
    .expect("seed")
    .check()
    .expect("seed statements");
}

/// 装 3 次 schema（中间写入业务数据）再走一次运行时入口 `define_common_functions_on`：
/// 每次都 Ready，schema 快照与数据条数完全不变，变更日志不重复。
async fn assert_schema_reinstall_idempotent(db: &Surreal<Any>) {
    let opts = SchemaInitOptions::embedded_only(RoomCodeVariant::Hd);
    let r1 = init_surreal_schema_on(db, &opts).await.expect("install #1");
    assert_eq!(r1.status, SchemaCheckStatus::Ready, "{}", r1.summary());
    let s1 = schema_snapshot(db).await;
    seed_declared_tables(db).await;
    let d1 = data_counts(db).await;
    let s1b = schema_snapshot(db).await;
    assert_eq!(s1, s1b, "写入只落在已声明表上，不应改变 schema 快照");
    for round in 2..=3 {
        let r = init_surreal_schema_on(db, &opts).await.expect("reinstall");
        assert_eq!(r.status, SchemaCheckStatus::Ready, "第 {round} 次：{}", r.summary());
        assert!(r.missing_functions.is_empty() && r.missing_tables.is_empty(), "{}", r.summary());
        assert_eq!(schema_snapshot(db).await, s1, "第 {round} 次安装后 schema 快照变化");
        assert_eq!(data_counts(db).await, d1, "第 {round} 次安装改动了业务数据");
    }
    define_common_functions_on(db).await.expect("define_common_functions_on");
    assert_eq!(schema_snapshot(db).await, s1, "define_common_functions_on 后 schema 快照变化");
    assert_eq!(data_counts(db).await, d1);
    let changelog = s1["storage_version"]["changelog"].as_array().cloned().unwrap_or_default();
    let mut versions: Vec<i64> = changelog.iter().filter_map(|c| c["version"].as_i64()).collect();
    let n = versions.len();
    versions.dedup();
    assert_eq!(n, versions.len(), "变更日志出现重复版本：{changelog:?}");
    println!(
        "SCHEMA_IDEMPOTENT functions={} tables={} changelog={} data={}",
        s1["db"]["functions"].as_object().map(|m| m.len()).unwrap_or(0),
        s1["tables"].as_object().map(|m| m.len()).unwrap_or(0),
        n,
        d1
    );
}

/// 多语句结果下标：事务语句是否占下标、错误语句的位置与后续语句是否继续执行。
async fn statement_indexing_report(db: &Surreal<Any>) -> String {
    let mut r = db
        .query("BEGIN TRANSACTION; CREATE txi:1 SET v = 1; RETURN 5; COMMIT TRANSACTION; RETURN 7;")
        .await
        .expect("tx query");
    let n = r.num_statements();
    let mut vals = Vec::new();
    for i in 0..n {
        let v: Result<SurlValue, _> = r.take(i);
        vals.push(match v {
            Ok(v) => v.into_json_value(),
            Err(e) => serde_json::json!({ "error": e.to_string() }),
        });
    }
    let idx5 = vals.iter().position(|v| v == &serde_json::json!(5));
    let idx7 = vals.iter().position(|v| v == &serde_json::json!(7));
    assert!(idx5.is_some() && idx7.is_some(), "事务内外的 RETURN 结果缺失：{vals:?}");

    let mut r = db
        .query("RETURN 1; THROW 'boom'; RETURN 3;")
        .await
        .expect("multi query");
    let errors = r.take_errors();
    let mut keys: Vec<usize> = errors.keys().copied().collect();
    keys.sort();
    assert_eq!(keys, vec![1], "错误应只在第 2 条语句：{errors:?}");
    assert!(errors[&1].to_string().contains("boom"), "{errors:?}");
    let third: Option<i64> = r.take(2).expect("statement after error");
    assert_eq!(third, Some(3), "报错之后的语句应照常执行");
    let first_err = db
        .query("RETURN 1; THROW 'boom'; RETURN 3;")
        .await
        .expect("multi query")
        .check()
        .err()
        .map(|e| e.to_string());
    assert!(first_err.as_deref().is_some_and(|e| e.contains("boom")), "{first_err:?}");
    format!("TX_INDEXING n={n} idx5={idx5:?} idx7={idx7:?} vals={vals:?}")
}

/// Record ID：数字开头的字符串键、数组键、需转义的键；`record_id_to_sql` 拼回 SurrealQL 能取回同一记录；
/// `RefU64` / `RefnoEnum` 往返。
async fn assert_record_id_roundtrip(db: &Surreal<Any>) {
    let site = RefU64::from_two_nums(24381, 10).0 as i64;
    db.query(
        "CREATE type::record('pe', $k) SET n = 1;\
         CREATE type::record('tree_idx', $arr) SET n = 2;\
         CREATE type::record('esc', $odd) SET n = 3;",
    )
    .bind(("k", "24383_8201".to_string()))
    .bind(("arr", vec![7997i64, site, 5]))
    .bind(("odd", "a-b c`d".to_string()))
    .await
    .expect("create")
    .check()
    .expect("create statements");
    let mut r = db
        .query("SELECT VALUE id FROM pe; SELECT VALUE id FROM tree_idx; SELECT VALUE id FROM esc;")
        .await
        .expect("select ids")
        .check()
        .expect("select ids ok");
    let pe_ids: Vec<RecordId> = r.take(0).expect("pe ids");
    let ti_ids: Vec<RecordId> = r.take(1).expect("tree_idx ids");
    let esc_ids: Vec<RecordId> = r.take(2).expect("esc ids");
    assert_eq!((pe_ids.len(), ti_ids.len(), esc_ids.len()), (1, 1, 1));

    let rid = &pe_ids[0];
    assert_eq!(rid.table.as_str(), "pe");
    assert_eq!(record_id_key_to_raw(&rid.key), "24383_8201");
    assert_eq!(RefU64::from(rid.clone()), RefU64::from_two_nums(24383, 8201));
    assert!(matches!(ti_ids[0].key, RecordIdKey::Array(_)), "{:?}", ti_ids[0].key);
    assert_eq!(record_id_key_to_raw(&esc_ids[0].key), "a-b c`d");

    let mut lits = Vec::new();
    for (id, n) in [(rid, 1i64), (&ti_ids[0], 2), (&esc_ids[0], 3)] {
        let lit = record_id_to_sql(id);
        let mut r = db
            .query(format!("SELECT VALUE n FROM {lit};"))
            .await
            .expect("select by literal")
            .check()
            .unwrap_or_else(|e| panic!("{lit}: {e}"));
        let got: Vec<i64> = r.take(0).expect("n");
        assert_eq!(got, vec![n], "按 record_id_to_sql 字面量 {lit} 取回失败");
        lits.push(lit);
    }
    let mut r = db
        .query("SELECT VALUE n FROM tree_idx:[7997]..=[7997, {}];")
        .await
        .expect("range")
        .check()
        .expect("range ok");
    let ranged: Vec<i64> = r.take(0).expect("range n");
    assert_eq!(ranged, vec![2], "数组键前缀区间 [P]..=[P, {{}}] 应覆盖子孙");

    let refs: Vec<RefnoEnum> = db
        .query("SELECT VALUE id FROM pe;")
        .await
        .expect("refs")
        .take(0)
        .expect("Vec<RefnoEnum>");
    assert_eq!(refs, vec![RefnoEnum::from(RefU64::from_two_nums(24383, 8201))]);
    println!("RECORD_ID_LITERALS {lits:?}");
}

async fn assert_pe_status_roundtrip(db: &Surreal<Any>) {
    use crate::pe::SPdmsElement;

    let element = SPdmsElement {
        refno: RefnoEnum::from("24381_331"),
        owner: RefnoEnum::from("24381_330"),
        noun: "EQUI".to_owned(),
        name: "/PUMP".to_owned(),
        dbnum: 7997,
        sesno: 7,
        ..Default::default()
    };
    let key = element.refno.to_pe_key();
    db.query(format!("INSERT INTO pe {};", element.gen_sur_json(Some(key.clone()))))
        .await.unwrap().check().unwrap();
    let read = || super::get_pe_on(db, element.refno);
    assert_eq!(read().await.unwrap(), Some(element.clone()));
    for (literal, expected) in [("'ready'", Some("ready")), ("NONE", None), ("NULL", None)] {
        db.query(format!("UPDATE {key} SET status_code={literal};"))
            .await.unwrap().check().unwrap();
        assert_eq!(read().await.unwrap().unwrap().status_code.as_deref(), expected);
    }
    assert!(super::get_pe_on(db, RefnoEnum::from("24381_332")).await.unwrap().is_none());
    db.query(format!("UPDATE {key} SET status_code=123;"))
        .await.unwrap().check().unwrap();
    assert!(read().await.is_err(), "非法状态码不能被当作缺省值");
}

#[tokio::test]
async fn compat402_pe_status_roundtrip_mem() {
    let db = mem_any("compat402", "pe_status").await;
    assert_pe_status_roundtrip(&db).await;
}

#[tokio::test]
#[ignore = "需要 S4A_SURREAL_URL 指向真实 SurrealDB 4.0.2 实例"]
async fn compat402_server_pe_status_roundtrip() {
    let cfg = server_cfg().expect("需要配置独立测试实例");
    let db = server_any(&cfg, &uniq("cc_pe_status"), "pe_status").await;
    assert_pe_status_roundtrip(&db).await;
}

async fn assert_optional_indexes_and_valves(db: &Surreal<Any>) {
    use crate::spatial::pipe::unlinked_valves_on;

    init_surreal_schema_on(db, &SchemaInitOptions::embedded_only(RoomCodeVariant::Hd))
        .await
        .unwrap();
    assert!(unlinked_valves_on(db).await.unwrap().is_empty());
    for _ in 0..2 {
        super::create_geom_index_on(db).await.unwrap();
        super::define_room_index_on(db).await.unwrap();
        super::define_ses_index_on(db).await.unwrap();
        super::define_fullname_index_on(db).await.unwrap();
    }
    for (table, index) in [
        ("neg_relate", "unique_neg_relate"),
        ("nearest_relate", "unique_nearest_relate"),
        ("room_relate", "unique_room_relate"),
        ("room_panel_relate", "unique_room_panel_relate"),
        ("ses", "date_index"),
        ("ses", "dbnum_index"),
        ("ses", "sesno_index"),
        ("pe", "fulltext_name"),
    ] {
        let info = take_json(db, &format!("INFO FOR TABLE {table};")).await;
        assert!(info["indexes"][index].is_string(), "{table}.{index}: {info}");
    }
    db.query(
        "CREATE pe:⟨24381_11⟩ SET name='Main Valve';
         CREATE pe:⟨24381_12⟩ SET name='Other Valve';
         CREATE VALV:one SET REFNO=pe:⟨24381_11⟩;
         CREATE VALV:two SET REFNO=pe:⟨24381_12⟩;
         CREATE FLOOR:base;
         RELATE pe:⟨24381_12⟩->nearest_relate->FLOOR:base;",
    )
    .await.unwrap().check().unwrap();
    let rows = unlinked_valves_on(db).await.unwrap();
    assert_eq!(rows, vec![RefnoEnum::from("24381_11")]);
    let names = take_json(db, "SELECT VALUE name FROM pe WHERE name @1@ 'main';").await;
    assert_eq!(names, serde_json::json!(["Main Valve"]));
}

#[tokio::test]
async fn compat402_optional_indexes_and_valves_mem() {
    let db = mem_any("compat402", "optional_indexes").await;
    assert_optional_indexes_and_valves(&db).await;
}

#[tokio::test]
#[ignore = "需要 S4A_SURREAL_URL 指向真实 SurrealDB 4.0.2 实例"]
async fn compat402_server_optional_indexes_and_valves() {
    let Some(cfg) = server_cfg() else {
        eprintln!("跳过：未设置 S4A_SURREAL_URL");
        return;
    };
    let db = server_any(&cfg, &uniq("cc_indexes"), "indexes").await;
    assert_optional_indexes_and_valves(&db).await;
}

#[tokio::test]
async fn compat402_schema_reinstall_is_idempotent_mem() {
    let db = mem_any("compat402", "schema_idem").await;
    assert_schema_reinstall_idempotent(&db).await;
}

#[tokio::test]
async fn compat402_unindexed_subtree_walks_owner_edges_and_filters_missing_records() {
    let db = mem_any("compat402", "owner_walk").await;
    init_surreal_schema_on(&db, &SchemaInitOptions::embedded_only(RoomCodeVariant::Hd))
        .await
        .expect("install schema");
    db.query(
        "CREATE pe:w SET noun = 'WORL', dbnum = 1;
         CREATE pe:s SET noun = 'SITE', dbnum = 1;
         CREATE pe:z SET noun = 'ZONE', dbnum = 1;
         CREATE pe:p SET noun = 'PIPE', dbnum = 1;
         INSERT RELATION INTO pe_owner [
            { id: pe_owner:[pe:w,0], in: pe:s, out: pe:w },
            { id: pe_owner:[pe:s,0], in: pe:z, out: pe:s },
            { id: pe_owner:[pe:z,0], in: pe:p, out: pe:z },
            { id: pe_owner:[pe:w,1], in: pe:missing, out: pe:w }
         ];",
    )
    .await
    .unwrap()
    .check()
    .unwrap();
    let mut results = db.query(
        "RETURN fn::subtree(pe:w);
         RETURN fn::find_deep_children_types(pe:s, ['PIPE', 'ZONE']);
         RETURN fn::subtree(pe:missing);
         RETURN fn::subtree(pe:p);",
    )
    .await
    .unwrap()
    .check()
    .unwrap();
    let mut keys = |index: usize| {
        let mut rows = results.take::<Vec<RecordId>>(index).unwrap();
        rows.sort();
        rows
    };
    let pe = |key: &str| RecordId::new("pe", key);
    assert_eq!(keys(0), ["p", "s", "w", "z"].map(pe));
    assert_eq!(keys(1), ["p", "z"].map(pe));
    assert!(keys(2).is_empty());
    assert_eq!(keys(3), [pe("p")]);

    // 深度回退需要穿过缺失的父节点，但不能把它当作有效结果。
    let mut depths = db
        .query(
            "CREATE pe:orphan SET noun = 'PIPE', dbnum = 1;
             INSERT RELATION INTO pe_owner [
                { id: pe_owner:[pe:missing,0], in: pe:orphan, out: pe:missing }
             ];
             RETURN fn::subtree_depth(pe:w, 1, 3);
             RETURN fn::subtree_depth(pe:missing, 0, 3);
             RETURN fn::subtree_depth(pe:w, 2, 2);
             RETURN fn::subtree_depth(pe:w, 0, 0);
             RETURN fn::subtree_depth(pe:w, 3, 2);
             RETURN fn::subtree_depth(pe:w, 1, 1);",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
    let mut level = |index: usize| {
        let mut rows = depths.take::<Vec<RecordId>>(index).unwrap();
        rows.sort();
        rows
    };
    assert_eq!(level(2), ["orphan", "p", "s", "z"].map(pe));
    assert_eq!(level(3), [pe("orphan")]);
    assert_eq!(level(4), ["orphan", "z"].map(pe));
    assert_eq!(level(5), [pe("w")]);
    assert!(level(6).is_empty());
    assert_eq!(level(7), [pe("s")]);
}

#[tokio::test]
async fn compat402_statement_indexing_mem() {
    let db = mem_any("compat402", "stmt_idx").await;
    println!("mem {}", statement_indexing_report(&db).await);
}

#[tokio::test]
async fn compat402_record_id_roundtrip_mem() {
    let db = mem_any("compat402", "rid").await;
    assert_record_id_roundtrip(&db).await;
}

// ---- 真实服务端用例（默认 #[ignore]） ----

#[tokio::test]
#[ignore = "需要 S4A_SURREAL_URL 指向真实 SurrealDB 4.0.2 实例"]
async fn compat402_server_version_auth_and_use_order() {
    let Some(cfg) = server_cfg() else {
        eprintln!("跳过：未设置 S4A_SURREAL_URL / S4A_SURREAL_USER / S4A_SURREAL_PASS");
        return;
    };
    let db = server_any(&cfg, &uniq("cc_ver"), "v").await;
    let ver = db.version().await.expect("version");
    println!("SERVER_VERSION {ver}");
    assert_eq!((ver.major, ver.minor, ver.patch), (4, 0, 2), "服务端版本识别");

    // 先登录再 use（core 本分支的连接顺序）：全新 NS/DB 被隐式创建，读写正常。
    let db = server_any(&cfg, &uniq("cc_new"), "d").await;
    let mut r = db
        .query("CREATE probe:1 SET v = 1; SELECT VALUE v FROM probe:1;")
        .await
        .expect("query");
    let v: Vec<i64> = r.take(1).expect("signin-then-use 读写");
    assert_eq!(v, vec![1]);

    // 旧顺序（f34be47 的写法：use 在 signin 之前）：只记录 4.x 行为，不断言。
    let ns_old = uniq("cc_old");
    let s: Surreal<Any> = Surreal::init();
    s.connect((cfg.url.as_str(), surrealdb::opt::Config::default().ast_payload()))
        .with_capacity(1000)
        .await
        .expect("connect");
    let use_res = s.use_ns(&ns_old).use_db("d").await.map_err(|e| e.to_string());
    s.signin(root_of(&cfg)).await.expect("signin");
    let outcome = match s
        .query("CREATE probe:1 SET v = 1; SELECT VALUE v FROM probe:1;")
        .await
    {
        Ok(mut r) => match r.take::<Vec<i64>>(1) {
            Ok(v) => format!("ok {v:?}"),
            Err(e) => format!("statement error: {e}"),
        },
        Err(e) => format!("query error: {e}"),
    };
    println!("USE_BEFORE_SIGNIN use={use_res:?} first_query={outcome}");
}

#[tokio::test]
#[ignore = "需要 S4A_SURREAL_URL 指向真实 SurrealDB 4.0.2 实例"]
async fn compat402_server_schema_reinstall_is_idempotent() {
    let Some(cfg) = server_cfg() else {
        eprintln!("跳过：未设置 S4A_SURREAL_URL");
        return;
    };
    let db = server_any(&cfg, &uniq("cc_idem"), "schema").await;
    assert_schema_reinstall_idempotent(&db).await;
}

#[tokio::test]
#[ignore = "需要 S4A_SURREAL_URL 指向真实 SurrealDB 4.0.2 实例"]
async fn compat402_server_statement_indexing_and_record_ids() {
    let Some(cfg) = server_cfg() else {
        eprintln!("跳过：未设置 S4A_SURREAL_URL");
        return;
    };
    let db = server_any(&cfg, &uniq("cc_stmt"), "s").await;
    println!("server {}", statement_indexing_report(&db).await);
    let db = server_any(&cfg, &uniq("cc_rid"), "r").await;
    assert_record_id_roundtrip(&db).await;
}

/// 生产初始化路径：`init_test_surreal`（读 DB_OPTION_FILE → ws 连接 → 登录 → use → 安装 schema →
/// DB.STYP 修正）在全新 4.0.2 实例上走通，就绪检查 Ready，再装一次仍 Ready。
#[tokio::test]
#[ignore = "需要 S4A_SURREAL_URL 与 DB_OPTION_FILE 指向真实 SurrealDB 4.0.2 实例"]
async fn compat402_server_init_test_surreal_path() {
    if server_cfg().is_none() || std::env::var("DB_OPTION_FILE").is_err() {
        eprintln!("跳过：未设置 S4A_SURREAL_URL / DB_OPTION_FILE");
        return;
    }
    let opt = crate::init_test_surreal()
        .await
        .expect("init_test_surreal 应在全新 4.0.2 实例上成功");
    let report = check_surreal_schema_on(&*super::SUL_DB, RoomCodeVariant::Hd)
        .await
        .expect("check schema");
    assert_eq!(report.status, SchemaCheckStatus::Ready, "{}", report.summary());
    define_common_functions()
        .await
        .expect("define_common_functions 再装一次");
    let again = check_surreal_schema_on(&*super::SUL_DB, RoomCodeVariant::Hd)
        .await
        .expect("check again");
    assert_eq!(again.status, SchemaCheckStatus::Ready, "{}", again.summary());
    let fixed = super::mdb::repair_string_db_styp()
        .await
        .expect("库里没有 DB 表时 repair_string_db_styp 应返回 0");
    assert_eq!(fixed, 0);
    println!(
        "INIT_TEST_SURREAL ok ns={} db={}",
        opt.surreal_ns, opt.project_name
    );
}

/// 断线恢复：由 reconnect_check.py 在测试写出就绪标记后重启服务端（同端口、同 SurrealKV 数据目录）。
#[tokio::test]
#[ignore = "需要 reconnect_check.py 驱动服务端重启"]
async fn compat402_server_reconnects_after_restart() {
    let Some(cfg) = server_cfg() else {
        eprintln!("跳过：未设置 S4A_SURREAL_URL");
        return;
    };
    let Ok(marker) = std::env::var("S4A_RECONNECT_MARKER") else {
        eprintln!("跳过：未设置 S4A_RECONNECT_MARKER");
        return;
    };
    let db = server_any(&cfg, "cc_reconnect", "r").await;
    db.query("UPSERT rc:1 SET v = 42;")
        .await
        .expect("seed")
        .check()
        .expect("seed ok");
    std::fs::write(&marker, "ready").expect("write marker");
    // harness 在服务端重启并通过 /health 后写出 `<marker>.restarted`。4.0.2 SDK 会在断线期间把请求挂起、
    // 重连后自动恢复会话（NS/DB 与登录），客户端可能完全看不到错误，所以这里不以「出现错误」为前提，
    // 而是断言：看到重启标记之后，查询仍能读回重启前写入的数据（SurrealKV 持久 + 会话恢复）。
    let restarted = format!("{marker}.restarted");
    let start = Instant::now();
    let (mut errs, mut timeline) = (0usize, Vec::<String>::new());
    let (mut max_lat, mut seen_restart_at, mut ok_after_restart) = (Duration::ZERO, None::<Instant>, 0usize);
    while start.elapsed() < Duration::from_secs(120) {
        let t = start.elapsed().as_secs_f32();
        let q0 = Instant::now();
        let res = tokio::time::timeout(Duration::from_secs(15), async {
            let mut r = db.query("SELECT VALUE v FROM rc:1;").await?;
            r.take::<Vec<i64>>(0)
        })
        .await;
        let lat = q0.elapsed();
        if lat > max_lat {
            max_lat = lat;
        }
        if lat > Duration::from_millis(500) && timeline.len() < 30 {
            timeline.push(format!("{t:.1}s slow {} ms", lat.as_millis()));
        }
        if seen_restart_at.is_none() && std::path::Path::new(&restarted).exists() {
            seen_restart_at = Some(Instant::now());
            timeline.push(format!("{t:.1}s restarted-marker"));
        }
        match res {
            Ok(Ok(v)) if v == vec![42] => {
                if seen_restart_at.is_some() {
                    ok_after_restart += 1;
                    if ok_after_restart >= 5 {
                        break;
                    }
                }
            }
            Ok(Ok(v)) => {
                errs += 1;
                timeline.push(format!("{t:.1}s unexpected {v:?}"));
            }
            Ok(Err(e)) => {
                errs += 1;
                if timeline.len() < 30 {
                    timeline.push(format!("{t:.1}s err {e}"));
                }
            }
            Err(_) => {
                errs += 1;
                if timeline.len() < 30 {
                    timeline.push(format!("{t:.1}s timeout"));
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    println!(
        "RECONNECT restarted={} ok_after_restart={ok_after_restart} errs={errs} max_latency_ms={} timeline={timeline:?}",
        seen_restart_at.is_some(),
        max_lat.as_millis()
    );
    assert!(seen_restart_at.is_some(), "120 s 内未看到 harness 的重启标记");
    assert!(ok_after_restart >= 5, "服务端重启后未能恢复读写：{timeline:?}");
}

async fn assert_implicit_children(db: &Surreal<Any>) {
    use super::e3d_db::query_pe_latest_sesno_on;
    use super::query::query_filter_children_on;
    init_surreal_schema_on(db, &SchemaInitOptions::embedded_only(RoomCodeVariant::Hd))
        .await
        .unwrap();
    assert_eq!(query_pe_latest_sesno_on(db, 17).await.unwrap(), 0);
    db.query(
        "CREATE pe:⟨24381_10⟩ SET noun='GENSEC', dbnum=17, sesno=NULL;
         CREATE pe:⟨24381_11⟩ SET noun='SPINE', deleted=false, dbnum=17, sesno=8;
         CREATE pe:⟨24381_12⟩ SET noun='SPINE', deleted=true, dbnum=17, sesno=6;
         CREATE SPINE:⟨24381_13⟩;
         INSERT RELATION INTO pe_owner [
            { id: pe_owner:[pe:⟨24381_10⟩,0], in: pe:⟨24381_11⟩, out: pe:⟨24381_10⟩ },
            { id: pe_owner:[pe:⟨24381_10⟩,1], in: pe:⟨24381_12⟩, out: pe:⟨24381_10⟩ },
            { id: pe_owner:[pe:⟨24381_10⟩,2], in: pe:⟨24381_13⟩, out: pe:⟨24381_10⟩ },
            { id: pe_owner:[pe:⟨24381_10⟩,3], in: pe:⟨24381_14⟩, out: pe:⟨24381_10⟩ }
         ];",
    ).await.unwrap().check().unwrap();
    let parent = RefnoEnum::from("24381_10");
    let child = RefnoEnum::from("24381_11");
    let implicit = RefnoEnum::from("24381_13");
    assert_eq!(query_pe_latest_sesno_on(db, 17).await.unwrap(), 8);
    assert_eq!(query_pe_latest_sesno_on(db, 18).await.unwrap(), 0);
    assert_eq!(query_filter_children_on(db, parent, &[]).await.unwrap(), [child]);
    let selected = query_filter_children_on(db, parent, &["MISSING_NOUN", "SPINE"]).await.unwrap();
    assert_eq!(selected, [child, implicit]);
    assert!(query_filter_children_on(db, parent, &["MISSING_NOUN"]).await.unwrap().is_empty());
    let mut results = db.query("RETURN fn::children(pe:⟨24381_10⟩);").await.unwrap().check().unwrap();
    // 和 2.1 一样，最后加载的 material_common.surql 需要完整的关系顺序，包括隐式子件。
    assert_eq!(
        results.take::<Vec<RefnoEnum>>(0).unwrap(),
        [child, RefnoEnum::from("24381_12"), implicit, RefnoEnum::from("24381_14")]
    );
}

#[tokio::test]
async fn compat402_implicit_children_mem() {
    assert_implicit_children(&mem_any("compat402", "implicit").await).await;
}

#[tokio::test]
#[ignore = "需要 S4A_SURREAL_URL 指向真实 SurrealDB 4.0.2 实例"]
async fn compat402_server_implicit_children() {
    let cfg = server_cfg().expect("需要配置独立测试实例");
    assert_implicit_children(&server_any(&cfg, &uniq("cc_implicit"), "implicit").await).await;
}

async fn assert_owner_neighbors(db: &Surreal<Any>) {
    use super::query::get_children_ele_nodes_on;
    init_surreal_schema_on(db, &SchemaInitOptions::embedded_only(RoomCodeVariant::Hd))
        .await
        .unwrap();
    db.query(
        "CREATE pe:⟨24381_10⟩ SET noun='BRAN';
         CREATE pe:⟨24381_11⟩ SET noun='VALV', refno=VALV:⟨24381_11⟩, owner=pe:⟨24381_10⟩, name='A';
         CREATE pe:⟨24381_12⟩ SET noun='GASK', refno=GASK:⟨24381_12⟩, owner=pe:⟨24381_10⟩, name='';
         CREATE pe:⟨24381_13⟩ SET noun='ELBO', refno=ELBO:⟨24381_13⟩, owner=pe:⟨24381_10⟩, name='C';
         INSERT RELATION INTO pe_owner [
            { id: pe_owner:[pe:⟨24381_10⟩,2], in: pe:⟨24381_13⟩, out: pe:⟨24381_10⟩ },
            { id: pe_owner:[pe:⟨24381_10⟩,0], in: pe:⟨24381_11⟩, out: pe:⟨24381_10⟩ },
            { id: pe_owner:[pe:⟨24381_10⟩,1], in: pe:⟨24381_12⟩, out: pe:⟨24381_10⟩ }
         ];",
    )
    .await
    .unwrap()
    .check()
    .unwrap();
    let nodes = get_children_ele_nodes_on(db, RefnoEnum::from("24381_10")).await.unwrap();
    assert_eq!(
        nodes.iter().map(|n| (n.name.as_str(), n.order)).collect::<Vec<_>>(),
        [("A", 0), ("GASK 1", 1), ("C", 2)]
    );
    let actual = take_json(
        db,
        "RETURN [
            fn::prev_type(pe:⟨24381_12⟩), fn::next_type(pe:⟨24381_12⟩),
            fn::next_pe_exclude_type(pe:⟨24381_11⟩, ['GASK']).noun,
            fn::prev_pe_exclude_type(pe:⟨24381_13⟩, ['GASK']).noun,
            fn::prev_pe(pe:⟨24381_11⟩), fn::next_pe(pe:⟨24381_13⟩),
            fn::prev_pe(pe:⟨24381_10⟩), fn::next_pe(pe:⟨24381_10⟩),
            fn::next_pe_exclude_type(pe:⟨24381_10⟩, []),
            fn::prev_pe_exclude_type(pe:⟨24381_10⟩, [])
        ];",
    )
    .await;
    assert_eq!(actual, serde_json::json!(["VALV", "ELBO", "ELBO", "VALV", null, null, null, null, null, null]));
}

#[tokio::test]
async fn compat402_owner_neighbors_mem() {
    assert_owner_neighbors(&mem_any("compat402", "neighbors").await).await;
}

#[tokio::test]
#[ignore = "需要 S4A_SURREAL_URL 指向真实 SurrealDB 4.0.2 实例"]
async fn compat402_server_owner_neighbors() {
    let cfg = server_cfg().expect("需要配置独立测试实例");
    assert_owner_neighbors(&server_any(&cfg, &uniq("cc_neighbors"), "neighbors").await).await;
}
