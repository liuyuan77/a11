//! 硬盘强类型：单盘序列号 + 容量显示值 + 介质类型枚举（[`DiskType`]）。
//!
//! # 与既有编码的关系
//!
//! - 库内 `terminal_disks` 三列：`serial TEXT` + `capacity TEXT`（如 `256GB SSD`）+
//!   `disk_type INTEGER`（枚举：0=机械，1=固态）；本模块是这三列的 Rust 强类型对应。
//! - 线上采集 JSON `disks` 为对象数组 `{"serial", "capacity", "disk_type"}`，
//!   与 `terminal_hello` 的并行数组 `disk_serials` / `disk_capacity` 同信息量；
//!   A11服务握手入口由 [`disk_entries_from_hello`] 归一成同一结构，协议形状不变。
//! - 排序口径沿用既有规则：先固态后机械，同类容量从大到小（见 `replace_terminal_disks`）。

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 介质类型枚举，与 `terminal_disks.disk_type` 列一一对应。
#[repr(i64)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum DiskType {
    /// 机械硬盘（默认，0）
    #[default]
    Hdd = 0,
    /// 固态硬盘（1）
    Ssd = 1,
}

impl DiskType {
    pub const fn as_i64(self) -> i64 {
        self as i64
    }

    pub const fn from_i64(v: i64) -> Option<Self> {
        match v {
            0 => Some(Self::Hdd),
            1 => Some(Self::Ssd),
            _ => None,
        }
    }

    /// 由容量显示值推断介质（兼容 `terminal_hello` 并行数组口径）。
    pub fn from_capacity(capacity: &str) -> Self {
        let upper = capacity.to_ascii_uppercase();
        if upper.contains("SSD") || capacity.contains("固态") {
            Self::Ssd
        } else {
            Self::Hdd
        }
    }
}

impl Serialize for DiskType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(self.as_i64())
    }
}

impl<'de> Deserialize<'de> for DiskType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = i64::deserialize(deserializer)?;
        Self::from_i64(v)
            .ok_or_else(|| serde::de::Error::custom(format!("非法 disk_type：{v}")))
    }
}

/// 单盘条目：序列号 + 容量显示值 + 介质类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DiskEntry {
    pub serial: String,
    pub capacity: String,
    pub disk_type: DiskType,
}

impl DiskEntry {
    pub fn new(serial: impl Into<String>, capacity: impl Into<String>, disk_type: DiskType) -> Self {
        Self {
            serial: serial.into(),
            capacity: capacity.into(),
            disk_type,
        }
    }

    /// 由握手并行数组的一段构造；介质按容量显示值推断（如 `512GB SSD`）。
    pub fn from_parts(serial: &str, capacity: &str) -> Self {
        Self::new(serial.trim(), capacity.trim(), DiskType::from_capacity(capacity))
    }

    /// 容量显示值转成用于排序的 GB 数值；无法识别时按 0。
    pub fn sort_gb(&self) -> f64 {
        let upper = self.capacity.to_ascii_uppercase();
        let mut num = String::new();
        let mut chars = upper.trim_start().chars().peekable();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_whitespace() {
                chars.next();
            } else if c.is_ascii_digit() || c == '.' {
                num.push(c);
                chars.next();
            } else {
                break;
            }
        }
        let v = num.parse::<f64>().unwrap_or(0.0);
        if upper.contains("TB") {
            v * 1024.0
        } else if upper.contains("GB") {
            v
        } else if upper.contains("MB") {
            v / 1024.0
        } else {
            v
        }
    }
}

/// `terminal_hello` 的并行数组（`disk_serials` + 按 `+` 拼接的 `disk_capacity`）
/// → 强类型单盘列表；按位置配对，无序列号的盘不入库。
pub fn disk_entries_from_hello(disk_serials: &[String], disk_capacity: &str) -> Vec<DiskEntry> {
    let capacities: Vec<&str> = disk_capacity
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    disk_serials
        .iter()
        .enumerate()
        .filter_map(|(i, serial)| {
            let serial = serial.trim();
            if serial.is_empty() {
                return None;
            }
            let capacity = capacities.get(i).copied().unwrap_or("");
            Some(DiskEntry::from_parts(serial, capacity))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_entry_serde_keeps_object_shape() {
        let e = DiskEntry::new("WD-WCC6YE9P3RSP", "2TB", DiskType::Hdd);
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v, serde_json::json!({"serial": "WD-WCC6YE9P3RSP", "capacity": "2TB", "disk_type": 0}));
        assert_eq!(serde_json::from_value::<DiskEntry>(v).unwrap(), e);
        assert!(serde_json::from_str::<DiskType>("2").is_err());
    }

    #[test]
    fn disk_entries_from_hello_pairs_by_position() {
        let serials = vec!["H1".to_string(), "S1".to_string()];
        let list = disk_entries_from_hello(&serials, "512GB + 256GB SSD");
        assert_eq!(
            list,
            vec![
                DiskEntry::new("H1", "512GB", DiskType::Hdd),
                DiskEntry::new("S1", "256GB SSD", DiskType::Ssd),
            ]
        );
        assert_eq!(list[0].sort_gb(), 512.0);
        assert_eq!(list[1].sort_gb(), 256.0);
    }
}
