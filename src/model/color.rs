// 8 位 sRGB 颜色，作为系统的标准存储格式。
// 移植自 bridge/src/color.rs。

use std::fmt;
use std::str::FromStr;

/// 8 位 sRGB 颜色，以 `Rgba8` 作为系统的标准存储格式。
///
/// 所有通道均为非线性 sRGB 编码（伽马矫正后的值），
/// 进行混合、滤镜等数学运算前，请先转换为线性浮点空间。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8, // 0 = 完全透明，255 = 完全不透明
}

impl Rgba8 {
    /// 创建新颜色（RGBA 全通道指定）
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// 创建不透明 RGB 颜色（Alpha 自动设为 255）
    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 0xFF }
    }

    /// 从 32 位 RGB 值创建（格式：0xRRGGBB，Alpha 自动为 255）
    pub const fn from_rgb_u32(rgb: u32) -> Self {
        Self {
            r: ((rgb >> 16) & 0xFF) as u8,
            g: ((rgb >> 8) & 0xFF) as u8,
            b: (rgb & 0xFF) as u8,
            a: 0xFF,
        }
    }

    /// 从 32 位十六进制值创建（格式：0xRRGGBBAA）
    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 24) & 0xFF) as u8,
            g: ((hex >> 16) & 0xFF) as u8,
            b: ((hex >> 8) & 0xFF) as u8,
            a: (hex & 0xFF) as u8,
        }
    }

    /// 将颜色转换为 32 位十六进制值（格式：0xRRGGBBAA）
    pub const fn to_hex(&self) -> u32 {
        (self.r as u32) << 24 | (self.g as u32) << 16 | (self.b as u32) << 8 | self.a as u32
    }

    /// 获取不含 Alpha 的 RGB 值（0xRRGGBB）
    pub const fn to_rgb_u32(&self) -> u32 {
        (self.r as u32) << 16 | (self.g as u32) << 8 | self.b as u32
    }

    /// 便捷方法：获取不透明颜色（忽略 Alpha，强制设为 255）
    pub const fn opaque(&self) -> Self {
        Self { r: self.r, g: self.g, b: self.b, a: 0xFF }
    }
}

impl FromStr for Rgba8 {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if !s.starts_with('#') || s.len() < 7 {
            return Err("Invalid hex color format, expected #RRGGBB or #RRGGBBAA".to_string());
        }
        let hex_str = &s[1..];
        let len = hex_str.len();
        if len != 6 && len != 8 {
            return Err("Hex string must be 6 or 8 characters".to_string());
        }
        let hex = u32::from_str_radix(hex_str, 16).map_err(|e| e.to_string())?;
        if len == 6 {
            Ok(Self::from_rgb_u32(hex))
        } else {
            Ok(Self::from_hex(hex))
        }
    }
}

impl fmt::Display for Rgba8 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.a == 0xFF {
            write!(f, "#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
        } else {
            write!(f, "#{:02X}{:02X}{:02X}{:02X}", self.r, self.g, self.b, self.a)
        }
    }
}

#[cfg(test)]
mod color_tests {
    use super::*;

    #[test]
    fn test_rgba8_constants() {
        let c = Rgba8::from_rgb_u32(0xFFA500);
        assert_eq!(c.r, 0xFF);
        assert_eq!(c.g, 0xA5);
        assert_eq!(c.b, 0x00);
        assert_eq!(c.a, 0xFF);
        assert_eq!(c.to_rgb_u32(), 0xFFA500);
    }
}
