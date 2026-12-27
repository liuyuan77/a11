//! 人事库派生视图（不落表）
//!
//! 花名册里的序号、性别、身份证原文、户籍地、籍贯、离职名单都不落列，
//! 由视图现场生成：
//! - 序号：`ROW_NUMBER()` 纯 SQL
//! - 离职名单：`hr_staff`（当年离职）UNION ALL `hr_leave`（往年归档）纯 SQL
//! - 性别 / 身份证原文 / 户籍地码：身份证 62 位压缩值需 Rust 解码，注册成 SQLite 标量函数
//! - 籍贯 / 户籍地中文：走内置码表 `area_code::display`（全量内置，不落库不同步）
//!
//! 函数注册在盘古建库/本地库连接上完成；A11服务不查人事视图（只读增量里的身份内容）。

use anyhow::Result;
use rusqlite::Connection;

use crate::model::IdCard;

/// 在连接上注册人事派生函数。查人事视图前必须调用（幂等：重复注册后者覆盖）。
pub fn register_hr_functions(conn: &Connection) -> Result<()> {
    // 身份证原文：0 / 非法 → 空串
    conn.create_scalar_function("hr_id_text", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, |ctx| {
        let v: i64 = ctx.get(0)?;
        if v == 0 {
            return Ok(rusqlite::types::Value::Text(String::new()));
        }
        Ok(rusqlite::types::Value::Text(IdCard::from_i64(v).to_string()))
    })?;

    // 性别：第 17 位（index 16）奇男偶女；0 / 非法 → 空串
    conn.create_scalar_function("hr_gender", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, |ctx| {
        let v: i64 = ctx.get(0)?;
        if v == 0 {
            return Ok(rusqlite::types::Value::Text(String::new()));
        }
        let b = IdCard::from_i64(v).to_bytes();
        let g = if b[16] % 2 == 1 { "男" } else { "女" };
        Ok(rusqlite::types::Value::Text(g.into()))
    })?;

    // 户籍地 6 位码：身份证前 6 位；0 → 0
    conn.create_scalar_function("hr_birth_code", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, |ctx| {
        let v: i64 = ctx.get(0)?;
        if v == 0 {
            return Ok(rusqlite::types::Value::Integer(0));
        }
        let b = IdCard::from_i64(v).to_bytes();
        let s = std::str::from_utf8(&b[0..6]).unwrap_or("000000");
        let code: i64 = s.parse().unwrap_or(0);
        Ok(rusqlite::types::Value::Integer(code))
    })?;

    // 籍贯中文：按码粒度还原——后两位 00 显示「省+市」，非 00 显示「省+市+县区」。
    // 用内置码表 a11-core::area_code::display（全量内置、不落库不同步），不依赖 temp 表。
    conn.create_scalar_function("hr_area_text", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, |ctx| {
        let code: i64 = ctx.get(0)?;
        Ok(rusqlite::types::Value::Text(crate::area_code::display(code)))
    })?;

    Ok(())
}

/// 创建人事派生视图（盘古建库时调用；不依赖 temp 表存在）。
/// `schema` = 视图所在库：`main` 用于内存测试，`hr` 用于独立人事源库。
pub fn create_hr_views_in(conn: &Connection, schema: &str) -> Result<()> {
    let q = |sql: &str| -> String {
        sql.replace(
            "CREATE VIEW IF NOT EXISTS ",
            &format!("CREATE VIEW IF NOT EXISTS {schema}."),
        )
    };
    conn.execute_batch(&q(
        // 序号：花名册展示序，按部门 + 用户 id 现场生成
        "CREATE VIEW IF NOT EXISTS v_hr_staff_seq AS
           SELECT user_id, dept_id,
                  ROW_NUMBER() OVER (ORDER BY dept_id, user_id) AS seq
             FROM hr_staff;

         -- 性别 / 身份证原文 / 户籍地码：从 id_card_i64 解压（自定义函数）
         CREATE VIEW IF NOT EXISTS v_hr_staff_identity AS
           SELECT user_id,
                  hr_gender(id_card_i64)  AS gender,
                  hr_id_text(id_card_i64) AS id_card_text,
                  hr_birth_code(id_card_i64) AS birth_code
             FROM hr_staff;

         -- 籍贯中文：native_code 走内置码表（hr_area_text 函数）
         CREATE VIEW IF NOT EXISTS v_hr_native AS
           SELECT user_id, hr_area_text(native_code) AS native_text
             FROM hr_staff;

         -- 户籍地中文：身份证前 6 位查地址码表
         CREATE VIEW IF NOT EXISTS v_hr_birthplace AS
           SELECT user_id, hr_area_text(hr_birth_code(id_card_i64)) AS birthplace_text
             FROM hr_staff;

         -- 离职人员：当年离职（hr_staff）UNION 往年归档（hr_leave），名单完整
         CREATE VIEW IF NOT EXISTS v_hr_leave AS
           SELECT user_id, dept_id, leave_time, '当年' AS src FROM hr_staff WHERE leave_time<>0
           UNION ALL
           SELECT user_id, dept_id, leave_time, '往年' AS src FROM hr_leave;",
    ))?;
    Ok(())
}

/// 兼容旧调用（main schema）。
pub fn create_hr_views(conn: &Connection) -> Result<()> {
    create_hr_views_in(conn, "main")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::IdCard;

    #[test]
    fn test_hr_functions_and_views() {
        let conn = Connection::open_in_memory().unwrap();
        // 建最小表结构供视图引用
        conn.execute_batch(
            "CREATE TABLE hr_staff (
                user_id INTEGER PRIMARY KEY, dept_id INTEGER DEFAULT 0,
                id_card_i64 INTEGER DEFAULT 0, native_code INTEGER DEFAULT 0,
                leave_time INTEGER DEFAULT 0, audit TEXT DEFAULT '[]');
             CREATE TABLE hr_leave (
                user_id INTEGER PRIMARY KEY, dept_id INTEGER DEFAULT 0,
                id_card_i64 INTEGER DEFAULT 0, native_code INTEGER DEFAULT 0,
                leave_time INTEGER DEFAULT 0, audit TEXT DEFAULT '[]');",
        )
        .unwrap();
        register_hr_functions(&conn).unwrap();
        create_hr_views(&conn).unwrap();

        // 一张真实身份证（校验位由 IdCard 重算，parse 只验形态）
        let id = IdCard::parse("340100199001012317").unwrap();
        conn.execute(
            "INSERT INTO hr_staff(user_id,dept_id,id_card_i64,native_code) VALUES (?1,?2,?3,?4)",
            rusqlite::params![1, 10, id.as_i64(), 340100i64],
        )
        .unwrap();
        // 往年离职归档
        conn.execute(
            "INSERT INTO hr_leave(user_id,dept_id,id_card_i64,native_code,leave_time) VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params![2, 11, 0i64, 341324i64, 1i64],
        )
        .unwrap();

        // 性别 / 身份证原文还原
        let gender: String = conn
            .query_row("SELECT gender FROM v_hr_staff_identity WHERE user_id=1", [], |r| r.get(0))
            .unwrap();
        assert!(gender == "男" || gender == "女");
        let text: String = conn
            .query_row("SELECT id_card_text FROM v_hr_staff_identity WHERE user_id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(text.len(), 18);

        // 籍贯：340100 市级 → 省+市；341324 县区 → 省+县区
        let native: String = conn
            .query_row("SELECT hr_area_text(native_code) FROM hr_staff WHERE user_id=1", [], |r| r.get(0))
            .unwrap();
        assert!(native.contains("安徽"), "籍贯应含省份，实际 {native}");
        let native2: String = conn
            .query_row("SELECT hr_area_text(native_code) FROM hr_leave WHERE user_id=2", [], |r| r.get(0))
            .unwrap();
        assert!(native2.contains("安徽"), "籍贯应含省份，实际 {native2}");

        // 序号视图
        let seq: i64 = conn
            .query_row("SELECT seq FROM v_hr_staff_seq WHERE user_id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(seq, 1);
    }
}
