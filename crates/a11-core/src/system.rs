//! 系统时区：兼容层与守护测试
//!
//! 全项目只有一个时区约定：**北京时间（Asia/Shanghai，UTC+8）**。
//! **真源在 `lib.rs` 顶层**：常量 `DEFAULT_TZ_OFFSET_MS` 与 `Default*` 类型别名。
//! 本文件只把旧路径 `SYSTEM_TZ_OFFSET_MS` / `System*` 重导出过去，值完全等同，
//! 让既有调用点零改动继续可用；新代码请用 `a11::Default*`。
//!
//! 默认时区真源在 const-time 的 `DEFAULT_OFFSET_MS`（`tz-beijing`/`tz-utc` feature），
//! lib.rs 只是重导出；除 `lib.rs` 与 server 的 `tls.rs`（证书必须 UTC）外不得再写
//! `Timezone::BEIJING` / `Timezone::DEFAULT`，由 `no_second_timezone_in_business_code` 拦下。
//!
//! # 为什么分两层
//!
//! - **默认别名在 crate 根**：`DefaultTimeId` 等就在 `a11::` 下，业务代码不再手写
//!   `TimeId<{ 偏移量 }>`，也不必绕进 `system` 模块找类型。
//! - **旧名不删**：`SystemId` / `SystemTimeId` 等是 `Default*` 的重导出，兼容既有代码。
//! - **编译期校验仍在**：`TimeId` / `Delta` / `Id` 的泛型 `OFFSET_MS` 仍是编译期常量，
//!   由 `DEFAULT_TZ_OFFSET_MS` 提供；需要别的时区直接 `TimeId<{OTHER}>`，泛型保持开放。
//!
//! # 存储约定
//!
//! 库里存的是**绝对毫秒**（`TimeId` 的 48 位、`created_at` 等整数列），与显示时区无关；
//! 时区只作用于两件事：①把毫秒还原成 `YYYY-MM-DD HH:MM:SS`；②把用户输入的日期解析成毫秒。
//! 这两件事都只走 `model::time` 的类型（`DefaultDateTime`），不在业务里手写偏移量。

/// 系统时区偏移（毫秒）。兼容重导出：**真源在 lib.rs 的 `DEFAULT_TZ_OFFSET_MS`**。
///
/// 业务代码请优先用 lib.rs 的 `Default*` 别名；本名只为旧调用点保留，值恒等。
pub use crate::DEFAULT_TZ_OFFSET_MS as SYSTEM_TZ_OFFSET_MS;

/// 系统时区名（IANA）。前端格式化、日志、导出文件头用它。
pub const SYSTEM_TZ_NAME: &str = "Asia/Shanghai";

/// 系统时区的可读标签（给界面与文档用）。
pub const SYSTEM_TZ_LABEL: &str = "北京时间（UTC+8）";

// ============================================================
// 系统时区下的领域类型（业务代码只用这些名字）
// ============================================================

// 以下 System* 是 lib.rs 中 Default* 的兼容重导出（值/类型完全等同）。
// 新代码请用 `a11::Default*`；旧路径继续可用，不会造成第二套时区。

/// 兼容名：见 [`crate::DefaultId`]
pub use crate::DefaultId as SystemId;
/// 兼容名：见 [`crate::DefaultTimeId`]
pub use crate::DefaultTimeId as SystemTimeId;
/// 默认时区下的增量包（定义在 [`crate::sync::SystemDelta`]，这里重导出兼容旧路径）。
pub use crate::sync::SystemDelta;
/// 兼容名：见 [`crate::DefaultDateTime`]
pub use crate::DefaultDateTime as SystemDateTime;
/// 兼容名：见 [`crate::DefaultTimeRange`]
pub use crate::DefaultTimeRange as SystemTimeRange;
/// 兼容名：见 [`crate::DefaultUser`]
pub use crate::DefaultUser as SystemUser;
/// 兼容名：见 [`crate::DefaultGroup`]
pub use crate::DefaultGroup as SystemGroup;
/// 兼容名：见 [`crate::DefaultRelation`]
pub use crate::DefaultRelation as SystemRelation;
/// 兼容名：见 [`crate::DefaultRelationSet`]
pub use crate::DefaultRelationSet as SystemRelationSet;
/// 兼容名：见 [`crate::DefaultTerminal`]
pub use crate::DefaultTerminal as SystemTerminal;

// ============================================================
// 守护：业务代码不得再引入第二个时区口径
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 遍历 workspace 里各 crate 的 `src/**/*.rs`，只认 `DEFAULT_TZ_*` 与 `Default*`
    ///（旧名 `SYSTEM_TZ_*` / `System*` 是重导出，等同可用）。
    ///
    /// 禁止：`Timezone::BEIJING`（绕过系统常量）、`BEIJING_OFFSET_MS`（旧名字）、
    /// `UtcDateTime`（业务里用 UTC 会与存储/显示口径打架）、其它 `Timezone::XXX`。
    ///
    /// 白名单只有两处：
    /// - `a11-core/src/lib.rs`（常量与 `Default*` 别名的真源）；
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
                if name.ends_with("a11-core/src/lib.rs")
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
            "业务代码出现第二个时区口径（请改用 crate::DEFAULT_TZ_OFFSET_MS / Default*）：\n{}",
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
        assert_eq!(SYSTEM_TZ_OFFSET_MS, crate::DEFAULT_TZ_OFFSET_MS);
        assert_eq!(SYSTEM_TZ_NAME, "Asia/Shanghai");
    }

    /// 兼容名与默认名必须是同一类型/同一常量，不得出现第二套时区。
    #[test]
    fn default_and_system_aliases_are_identical() {
        let a: SystemTimeId = SystemTimeId::new(12345);
        let b: crate::DefaultTimeId = a; // 类型相同才能直接赋值
        assert_eq!(a.as_i64(), b.as_i64());

        let id: SystemId = crate::DefaultId::from_raw(42);
        let _same: crate::DefaultId = id;
        let owner = crate::resource::ResourceId::new(crate::DefaultId::from_raw(1));
        let cs: SystemDelta = crate::sync::Delta::new(
            owner,
            crate::DefaultTimeId::new(1).to_id(crate::model::IdKind::Delta),
            crate::DefaultTimeId::new(2).to_id(crate::model::IdKind::Delta),
            Vec::new(),
        );
        let _same2: crate::sync::Delta<{ SYSTEM_TZ_OFFSET_MS }> = cs;
    }
}
