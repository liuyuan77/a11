//! 内置行政区划代码—地址名称对应表（GB/T 2260）。
//!
//! 全量码表以 `include_str!` 编进二进制，**不落用户库、不随增量同步**——
//! 它是国标通用参考数据（6826 行 = 6824 国标 + 2 市辖区汇总码，含历史码与后继码），各端共用同一版本，
//! 随程序发版更新。花名册录入籍贯时从这里**选择**，不手输六位码。
//!
//! 两种用法：
//! - 纯 Rust 查询：`by_code` / `search` / `iter`，供选择式录入与校验。
//! - SQL 视图 JOIN：把内置数据灌进本地库的临时表（`create_temp_table`），
//!   视图按 `native_code` 关联还原「省+市（+县区）」，无需落盘、无需同步。
//!
//! 粒度口径：国标六位「省 2 + 市 2 + 县区 2」；市级汇总后两位为 00（如合肥 340100），
//! 到县区写完整码（如泗县 341324）。视图按码末两位判层级还原。

use std::str::FromStr;

use anyhow::{Context, Result};
use rusqlite::Connection;

/// 全量码表原文（6826 行 CSV，编译期嵌入）。
pub const RAW_CSV: &str = include_str!("area_codes.csv");

/// 状态：现行 / 已撤销 / 变更。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AreaStatus {
    Active,
    Retired,
    Changed,
    Unknown,
}

impl From<&str> for AreaStatus {
    fn from(s: &str) -> Self {
        match s.trim() {
            "active" => AreaStatus::Active,
            "retired" => AreaStatus::Retired,
            "变更" | "changed" => AreaStatus::Changed,
            _ => AreaStatus::Unknown,
        }
    }
}

/// 一条行政区划记录，对应 `areas.csv` 一行。
#[derive(Clone, Debug)]
pub struct AreaCode {
    pub code: i64,
    pub name: String,
    pub level: String,
    pub province: String,
    pub city: String,
    pub parent_code: i64,
    pub path: String,
    pub status: AreaStatus,
    pub start_year: i64,
    pub end_year: i64,
    pub new_code: String,
    pub source: String,
}

fn cell<'a>(row: &[&'a str], i: usize) -> &'a str {
    row.get(i).copied().unwrap_or("")
}

fn parse_i(s: &str) -> i64 {
    i64::from_str(s.trim()).unwrap_or(0)
}

/// 逐行解析内置 CSV；表头自动跳过。
pub fn iter() -> impl Iterator<Item = AreaCode> + 'static {
    RAW_CSV.lines().skip(1).filter(|l| !l.trim().is_empty()).filter_map(|line| {
        let c: Vec<&str> = line.split(',').collect();
        if c.len() < 12 {
            return None;
        }
        Some(AreaCode {
            code: parse_i(cell(&c, 0)),
            name: cell(&c, 1).to_string(),
            level: cell(&c, 2).to_string(),
            province: cell(&c, 3).to_string(),
            city: cell(&c, 4).to_string(),
            parent_code: parse_i(cell(&c, 5)),
            path: cell(&c, 6).to_string(),
            status: AreaStatus::from(cell(&c, 7)),
            start_year: parse_i(cell(&c, 8)),
            end_year: parse_i(cell(&c, 9)),
            new_code: cell(&c, 10).to_string(),
            source: cell(&c, 11).to_string(),
        })
    })
}

/// 当前有效视图：同一 code 只保留一行（生命周期里同码可能因改名/改属出现多行）。
/// 优先 active，其次 changed，最后 retired；供查询、选择与灌表使用。
pub fn current_iter() -> impl Iterator<Item = AreaCode> + 'static {
    use std::collections::HashMap;
    let mut best: HashMap<i64, AreaCode> = HashMap::new();
    let rank = |s: AreaStatus| match s {
        AreaStatus::Active => 0u8,
        AreaStatus::Changed => 1,
        AreaStatus::Retired => 2,
        AreaStatus::Unknown => 3,
    };
    for a in iter() {
        let take = match best.get(&a.code) {
            None => true,
            Some(cur) => rank(a.status) < rank(cur.status),
        };
        if take {
            best.insert(a.code, a);
        }
    }
    let mut v: Vec<AreaCode> = best.into_values().collect();
    v.sort_by_key(|a| a.code);
    v.into_iter()
}

/// 按六位码查当前有效记录。
pub fn by_code(code: i64) -> Option<AreaCode> {
    current_iter().find(|a| a.code == code)
}

/// 选择式录入：按名称或路径前缀搜索（按输入关键词片段匹配，现行码优先）。
/// 返回最多 `limit` 条，`active` 排在 `retired`/`changed` 前。
pub fn search(keyword: &str, limit: usize) -> Vec<AreaCode> {
    let kw = keyword.trim();
    if kw.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<AreaCode> = current_iter()
        .filter(|a| a.name.contains(kw) || a.path.contains(kw))
        .collect();
    hits.sort_by_key(|a| (a.status != AreaStatus::Active, a.code));
    hits.truncate(limit);
    hits
}

/// 文本 → 国标码（导入花名册籍贯列用）。
///
/// 输入形如「四川遂宁」「安徽泗县」「安徽合肥」——省名（可带/不带“省/市/自治区”后缀）
/// 加市名或县名，粒度随文本：仅到市 → 市码（`后两位 00`），精确到县 → 县码。
/// 保守策略：只在**唯一精确匹配**时返回码；歧义或匹配不到返回 `None`，由导入方记警告、
/// 留空让用户在选择式录入里人工确认（不猜码）。
pub fn resolve_by_text(text: &str) -> Option<i64> {
    let t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if t.is_empty() {
        return None;
    }
    // 去掉常见行政后缀，得到名称主干
    let strip_sfx = |s: &str| -> String {
        for suf in [
            "维吾尔自治区", "壮族自治区", "回族自治区", "自治区", "省", "市", "县", "区", "旗",
        ] {
            if let Some(x) = s.strip_suffix(suf) {
                return x.to_string();
            }
        }
        s.to_string()
    };

    // 精确匹配：省名（原名或去后缀）+ 市名/县名（原名或去后缀）== 文本。
    // 收集省名两种写法，任一命中即算，兼容「安徽合肥」与「安徽省合肥市」。
    let mut hits: Vec<i64> = Vec::new();
    for a in current_iter() {
        // 籍贯只认现行码；历史码（同名旧治）不作为候选，避免歧义
        if a.status != AreaStatus::Active {
            continue;
        }
        let provs = [a.province.clone(), strip_sfx(&a.province)];
        let cityforms = [a.city.clone(), strip_sfx(&a.city)];
        let nameforms = [a.name.clone(), strip_sfx(&a.name)];
        let mut hit = false;
        if a.level == "prefecture" {
            for p in &provs {
                for c in &cityforms {
                    if format!("{p}{c}") == t {
                        hit = true;
                    }
                }
            }
        } else if a.level == "county" {
            for p in &provs {
                for n in &nameforms {
                    if format!("{p}{n}") == t {
                        hit = true;
                    }
                }
            }
        }
        if hit {
            hits.push(a.code);
        }
    }
    hits.sort_unstable();
    hits.dedup();
    if hits.len() == 1 {
        Some(hits[0])
    } else {
        None // 0 个或多于 1 个都不猜
    }
}

/// 还原显示名：市级码（后两位 00）显示「省+市」，县区码显示「省+市+县区」。
/// 已撤销码追加「（已撤销→后继 X）」。`code=0` 返回空串。
pub fn display(code: i64) -> String {
    if code == 0 {
        return String::new();
    }
    match by_code(code) {
        None => String::new(),
        Some(a) => {
            let mut s = if code % 100 == 0 {
                format!("{}{}", a.province, a.city)
            } else {
                format!("{}{}{}", a.province, a.city, a.name)
            };
            if a.status == AreaStatus::Retired && !a.new_code.is_empty() {
                s.push_str(&format!("（已撤销→{}）", a.new_code));
            }
            s
        }
    }
}

/// 内置表的临时表名（供 SQL 视图 JOIN）。
pub const TEMP_TABLE: &str = "temp.hr_area_code";

/// 建表 + 灌入全部内置数据（在调用方连接的 `temp` 库上）。
/// 临时表随连接关闭消失，不落盘、不进备份、不随增量同步。
pub fn create_temp_table(conn: &Connection) -> Result<usize> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS hr_area_code (
             code INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             level TEXT NOT NULL DEFAULT '',
             province TEXT NOT NULL DEFAULT '',
             city TEXT NOT NULL DEFAULT '',
             parent_code INTEGER NOT NULL DEFAULT 0,
             path TEXT NOT NULL DEFAULT '',
             status TEXT NOT NULL DEFAULT '',
             start_year INTEGER NOT NULL DEFAULT 0,
             end_year INTEGER NOT NULL DEFAULT 0,
             new_code TEXT NOT NULL DEFAULT '',
             source TEXT NOT NULL DEFAULT ''
         );
         DELETE FROM hr_area_code;",
    )
    .context("建地址码临时表失败")?;

    let mut stmt = conn
        .prepare(
            "INSERT INTO hr_area_code
             (code,name,level,province,city,parent_code,path,status,start_year,end_year,new_code,source)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        )
        .context("准备地址码插入失败")?;
    let tx = conn.unchecked_transaction().context("开启地址码事务失败")?;
    let mut n = 0usize;
    for a in current_iter() {
        stmt.execute((
            a.code,
            &a.name,
            &a.level,
            &a.province,
            &a.city,
            a.parent_code,
            &a.path,
            format!("{:?}", a.status).to_lowercase(),
            a.start_year,
            a.end_year,
            &a.new_code,
            &a.source,
        ))
        .with_context(|| format!("插入地址码 {} 失败", a.code))?;
        n += 1;
    }
    drop(stmt);
    tx.commit().context("提交地址码事务失败")?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_has_full_dataset() {
        let n = iter().count();
        assert_eq!(n, 6826, "内置码表应为 6826 行（6824 国标 + 2 市辖区汇总码）");
        let cur = current_iter().count();
        assert_eq!(cur, 6453, "去重后当前有效码应为 6453 个");
    }

    #[test]
    fn key_codes_present() {
        // 省级 / 市级汇总（后两位 00）/ 县区完整码 / 历史码
        assert_eq!(by_code(340000).unwrap().name, "安徽省");
        assert_eq!(by_code(340100).unwrap().name, "合肥市");
        assert_eq!(by_code(341324).unwrap().name, "泗县");
        assert_eq!(by_code(342201).unwrap().status, AreaStatus::Retired);
        assert_eq!(by_code(342201).unwrap().new_code, "341302");
    }

    #[test]
    fn status_counts() {
        let active = iter().filter(|a| a.status == AreaStatus::Active).count();
        let retired = iter().filter(|a| a.status == AreaStatus::Retired).count();
        let changed = iter().filter(|a| a.status == AreaStatus::Changed).count();
        assert_eq!((active, retired, changed), (3212, 3241, 373));
    }

    #[test]
    fn resolve_by_text_cases() {
        assert_eq!(resolve_by_text("四川遂宁"), Some(510900)); // 市码，后两位 00
        assert_eq!(resolve_by_text("安徽泗县"), Some(341324)); // 县码
        assert_eq!(resolve_by_text("安徽合肥"), Some(340100)); // 市码
        assert_eq!(resolve_by_text("湖北十堰"), Some(420300)); // 市码
        assert_eq!(resolve_by_text("安徽省合肥市"), Some(340100)); // 带后缀
        assert_eq!(resolve_by_text(""), None);
        assert_eq!(resolve_by_text("不存在的地方"), None);
    }

    #[test]
    fn display_by_granularity() {
        assert_eq!(display(0), "");
        assert_eq!(display(340100), "安徽省合肥市");
        assert!(display(341324).contains("泗县"));
        assert!(display(342201).contains("已撤销"));
    }

    #[test]
    fn search_prefers_active() {
        let hits = search("合肥", 5);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].status, AreaStatus::Active);
    }

    #[test]
    fn temp_table_loads_all() {
        let conn = Connection::open_in_memory().unwrap();
        let n = create_temp_table(&conn).unwrap();
        assert_eq!(n, 6453);
        let got: i64 = conn
            .query_row("SELECT count(*) FROM hr_area_code", [], |r| r.get(0))
            .unwrap();
        assert_eq!(got, 6453);
        let name: String = conn
            .query_row("SELECT name FROM hr_area_code WHERE code=340100", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "合肥市");
        // 汇总码（老身份证上的市辖区）也在表内
        let nm: String = conn
            .query_row("SELECT name FROM hr_area_code WHERE code=340101", [], |r| r.get(0))
            .unwrap();
        assert_eq!(nm, "市辖区");
        // 重复 code 只保留当前有效行（东郊区→东丽区）
        let name: String = conn
            .query_row("SELECT name FROM hr_area_code WHERE code=120110", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "东丽区");
    }
}
