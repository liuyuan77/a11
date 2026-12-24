//! MAC 地址强类型：48 位压缩值（[`I64`]）+ 联网类型枚举（[`MacNetType`]）。
//!
//! # 与既有编码的关系
//!
//! - 库内 `terminal_macs` 两列：`mac INTEGER`（48 位压缩值，0xAABBCCDDEEFF）+
//!   `net_type INTEGER`（枚举：0=有线，1=无线）；本模块是这两列的 Rust 强类型对应。
//! - `I64` 的线上 `Serialize` 是 8 字节小端 base64，而 IT 全量包 `macs[]` 数组
//!   历来以裸十进制整数表达 `mac`。因此 [`MacEntry`] 手写 serde，**保持
//!   `{"mac": <i64>, "net_type": <0|1>}` 整数形状**，避免库内与包内编码漂移，
//!   同时不破坏 `db.rs` 侧 `chain_i64` 的投影读取与历史数据。
//! - MAC 展示不直接用 `I64::to_hex()`（16 位补零），一律走
//!   [`crate::util::mac_i64_to_text`] 还原 `AA-BB-CC-DD-EE-FF`；无线项在
//!   采集上报文本层保留 `无线 ` 前缀，落库时剥前缀只存 `net_type=1`。

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{util, I64};

/// 联网类型枚举，与 `terminal_macs.net_type` 列一一对应。
#[repr(i64)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum MacNetType {
    /// 有线（默认，0）
    #[default]
    Wired = 0,
    /// 无线（1；上报文本带 `无线` / `wireless` / `wifi` 前缀）
    Wireless = 1,
}

impl MacNetType {
    pub const fn as_i64(self) -> i64 {
        self as i64
    }

    pub const fn from_i64(v: i64) -> Option<Self> {
        match v {
            0 => Some(Self::Wired),
            1 => Some(Self::Wireless),
            _ => None,
        }
    }
}

impl Serialize for MacNetType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(self.as_i64())
    }
}

impl<'de> Deserialize<'de> for MacNetType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = i64::deserialize(deserializer)?;
        Self::from_i64(v)
            .ok_or_else(|| serde::de::Error::custom(format!("非法 net_type：{v}")))
    }
}

/// 一条 MAC 锚点：48 位压缩值 + 有线/无线枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct MacEntry {
    pub mac: I64,
    pub net_type: MacNetType,
}

impl MacEntry {
    pub const fn new(mac: I64, net_type: MacNetType) -> Self {
        Self { mac, net_type }
    }

    /// 采集上报文本 → `MacEntry`（剥无线前缀、压 48 位 i64）；非法或空 MAC 返回 `None`。
    pub fn from_text(text: &str) -> Option<Self> {
        let (net_type, clean) = crate::terminal::mac_net_type_and_text(text);
        let value = util::mac_text_to_i64(clean);
        if value == 0 {
            return None;
        }
        Some(Self {
            mac: I64::from_i64(value),
            net_type: MacNetType::from_i64(net_type).unwrap_or_default(),
        })
    }

    /// 还原采集上报文本：`AA-BB-CC-DD-EE-FF`，无线项前缀 `无线 `；空 MAC 返回空串。
    pub fn to_text(self) -> String {
        let clean = util::mac_i64_to_text(self.mac.as_i64());
        if clean.is_empty() {
            return String::new();
        }
        if self.net_type == MacNetType::Wireless {
            format!("无线 {clean}")
        } else {
            clean
        }
    }

    /// 48 位压缩整数值（SQLite INTEGER 绑定口径）。
    pub const fn as_i64(self) -> i64 {
        self.mac.as_i64()
    }
}

impl Serialize for MacEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = serializer.serialize_struct("MacEntry", 2)?;
        st.serialize_field("mac", &self.as_i64())?;
        st.serialize_field("net_type", &self.net_type.as_i64())?;
        st.end()
    }
}

#[derive(Deserialize)]
struct MacEntryWire {
    mac: i64,
    #[serde(default)]
    net_type: i64,
}

impl<'de> Deserialize<'de> for MacEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let w = MacEntryWire::deserialize(deserializer)?;
        Ok(Self {
            mac: I64::from_i64(w.mac),
            net_type: MacNetType::from_i64(w.net_type).unwrap_or_default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_entry_from_text_keeps_net_type() {
        let wired = MacEntry::from_text("AA-BB-CC-DD-EE-01").unwrap();
        assert_eq!(wired.as_i64(), 0xAABBCCDDEE01);
        assert_eq!(wired.net_type, MacNetType::Wired);
        assert_eq!(wired.to_text(), "AA-BB-CC-DD-EE-01");

        let wireless = MacEntry::from_text("无线 aa:bb:cc:dd:ee:02").unwrap();
        assert_eq!(wireless.as_i64(), 0xAABBCCDDEE02);
        assert_eq!(wireless.net_type, MacNetType::Wireless);
        assert_eq!(wireless.to_text(), "无线 AA-BB-CC-DD-EE-02");
        assert!(MacEntry::from_text("invalid").is_none());
    }

    #[test]
    fn mac_entry_serde_keeps_integer_wire_shape() {
        let e = MacEntry::new(I64::from_i64(0xAABBCCDDEEFF), MacNetType::Wireless);
        let v = serde_json::to_value(e).unwrap();
        assert_eq!(v, serde_json::json!({"mac": 0xAABBCCDDEEFFi64, "net_type": 1}));
        let back: MacEntry = serde_json::from_value(v).unwrap();
        assert_eq!(back, e);
        assert!(serde_json::from_str::<MacNetType>("2").is_err());
    }
}
