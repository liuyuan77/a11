//! 系统级常量：**时区**
//!
//! 全项目只有一个时区约定：**北京时间（Asia/Shanghai，UTC+8）**。
//! 这是本 crate 里**唯一**允许提到时区的地方——业务代码一律用这里的别名与常量，
//! 不再直接引用 `Timezone::BEIJING`、也不出现 `UTC`（TLS 证书例外，证书本来就必须是 UTC）。
//!
//! # 为什么要有这一层
//!
//! - **单一权威**：偏移、名字、类型别名集中在一处，换时区只改这一文件，
//!   业务代码零改动（`System*` 名字不变，只有它背后的偏移变）。
//! - **与地名解耦**：类型名表达的是「系统时区」这个约定，不是「北京」这个地点。
//!   部署到别处或多地域时，`SystemBlock` 不会变成谎话。
//! - **编译期校验仍在**：`TimeId` / `Block` / `Id` 的泛型 `OFFSET_MS` 是编译期常量，
//!   由这里的 `SYSTEM_TZ_OFFSET_MS` 提供——**不要**改成运行时常量，那会丢掉编译期保证。
//!
//! # 存储约定
//!
//! 库里存的是**绝对毫秒**（`TimeId` 的 48 位、`created_at` 等整数列），与显示时区无关；
//! 时区只作用于两件事：①把毫秒还原成 `YYYY-MM-DD HH:MM:SS`；②把用户输入的日期解析成毫秒。
//! 这两件事都只走 `model::time` 的类型（`SystemDateTime`），不在业务里手写偏移量。

/// 系统时区偏移（毫秒）。北京 = UTC+8。
///
/// 唯一来源：`const_time::Timezone::BEIJING`。业务代码请引用本常量，
/// 不要直接写 `28800000` 或 `Timezone::BEIJING`。
pub const SYSTEM_TZ_OFFSET_MS: i64 = const_time::Timezone::BEIJING;

/// 系统时区名（IANA）。前端格式化、日志、导出文件头用它。
pub const SYSTEM_TZ_NAME: &str = "Asia/Shanghai";

/// 系统时区的可读标签（给界面与文档用）。
pub const SYSTEM_TZ_LABEL: &str = "北京时间（UTC+8）";

// ============================================================
// 系统时区下的领域类型（业务代码只用这些名字）
// ============================================================

/// 系统时区下的 ID（kind + 48 位时间）
pub type SystemId = crate::model::id::Id<{ SYSTEM_TZ_OFFSET_MS }>;
/// 系统时区下的 ID 生成器（盘古建库、各表发号用）
pub type SystemTimeId = crate::model::id::TimeId<{ SYSTEM_TZ_OFFSET_MS }>;
/// 系统时区下的数据块（块链、流程全量块）
pub type SystemBlock = crate::model::sync::Block<{ SYSTEM_TZ_OFFSET_MS }>;
/// 系统时区下的日期时间（显示还原、输入解析）
pub type SystemDateTime = const_time::BeijingDateTime;
/// 系统时区下的时间区间
pub type SystemTimeRange = const_time::BeijingTimeRange;
/// 系统时区下的用户
pub type SystemUser = crate::model::principal::User<{ SYSTEM_TZ_OFFSET_MS }>;
/// 系统时区下的组（群 / 部门）
pub type SystemGroup = crate::model::principal::Group<{ SYSTEM_TZ_OFFSET_MS }>;
/// 系统时区下的关系
pub type SystemRelation = crate::model::principal::Relation<{ SYSTEM_TZ_OFFSET_MS }>;
/// 系统时区下的关系集
pub type SystemRelationSet = crate::model::principal::RelationSet<{ SYSTEM_TZ_OFFSET_MS }>;
/// 系统时区下的终端
pub type SystemTerminal = crate::model::principal::Terminal<{ SYSTEM_TZ_OFFSET_MS }>;

// ============================================================
// 守护：业务代码不得再引入第二个时区口径
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 遍历 workspace 里各 crate 的 `src/**/*.rs`，只认 `SYSTEM_TZ_*` 与 `System*`。
    ///
    /// 禁止：`Timezone::BEIJING`（绕过系统常量）、`BEIJING_OFFSET_MS`（旧名字）、
    /// `UtcDateTime`（业务里用 UTC 会与存储/显示口径打架）、其它 `Timezone::XXX`。
    ///
    /// 白名单只有两处：
    /// - 本文件（定义的落脚点）；
    /// - `a11-server/src/server/tls.rs`（证书有效期按规范必须是 UTC）。
    #[test]
    fn no_second_timezone_in_business_code() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crate 目录")
            .to_path_buf();
        let mut scanned = 0usize;
        let mut bad: Vec<String> = Vec::new();

        let crates_dir = root.join("crates");
        let Ok(entries) = std::fs::read_dir(&crates_dir) else {
            return; // 打包/裁剪环境没有源码目录时跳过
        };
        for entry in entries.flatten() {
            let src = entry.path().join("src");
            if !src.is_dir() {
                continue;
            }
            walk(&src, &mut |path, text| {
                scanned += 1;
                let name = path.to_string_lossy().replace('\\', "/");
                if name.ends_with("a11-core/src/system.rs")
                    || name.ends_with("a11-server/src/server/tls.rs")
                {
                    return;
                }
                for (no, line) in text.lines().enumerate() {
                    let code = line.split("//").next().unwrap_or("");
                    let hit = code.contains("Timezone::BEIJING")
                        || code.contains("BEIJING_OFFSET_MS")
                        || code.contains("UtcDateTime")
                        || (code.contains("Timezone::") && !code.contains("Timezone::BEIJING"));
                    if hit {
                        bad.push(format!("{name}:{}: {}", no + 1, line.trim()));
                    }
                }
            });
        }

        assert!(scanned > 0, "没扫到源码，守护失效");
        assert!(
            bad.is_empty(),
            "业务代码出现第二个时区口径（请改用 crate::system::SYSTEM_TZ_OFFSET_MS / System*）：\n{}",
            bad.join("\n")
        );
    }

    fn walk(dir: &std::path::Path, f: &mut impl FnMut(&std::path::Path, &str)) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, f);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    f(&path, &text);
                }
            }
        }
    }

    #[test]
    fn system_tz_is_utc_plus_eight() {
        assert_eq!(SYSTEM_TZ_OFFSET_MS, 8 * 60 * 60 * 1000);
        assert_eq!(SYSTEM_TZ_NAME, "Asia/Shanghai");
    }
}
