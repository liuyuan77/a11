// ============================================================
// datetime_string.rs
// ============================================================

//! DateTime 的 const 字符串/字节数组转换扩展。

use super::DateTime;

impl<const OFFSET_MS: i64> DateTime<OFFSET_MS> {
    pub const fn to_compact_date(&self) -> Option<[u8; 8]> {
        let (y, m, d) = self.ymd();

        // 年范围：四位无符号
        if y < 0 || y > 9999 { return None; }

        // 不用检查月、日的规范性，来源自带规范性规整

        let mut buf = [0u8; 8];

        // 日（2 位）
        buf[7] = b'0' + (d % 10) as u8;
        buf[6] = b'0' + (d / 10) as u8;

        // 月（2 位）
        buf[5] = b'0' + (m % 10) as u8;
        buf[4] = b'0' + (m / 10) as u8;

        // 年（4 位）
        let mut v = y;

        buf[3] = b'0' + (v % 10) as u8; v /= 10;
        buf[2] = b'0' + (v % 10) as u8; v /= 10;
        buf[1] = b'0' + (v % 10) as u8; v /= 10;
        buf[0] = b'0' + (v % 10) as u8;

        Some(buf)
    }

    pub const fn to_iso_date(&self) -> Option<[u8; 10]> {
        let (y, m, d) = self.ymd();

        // 年范围：四位无符号
        if y < 0 || y > 9999 { return None; }

        // 不用检查月、日的规范性，来源自带规范性规整

        let mut buf = [0u8; 10];

        // 日（2 位）
        buf[9] = b'0' + (d % 10) as u8;
        buf[8] = b'0' + (d / 10) as u8;
        buf[7] = b'-';

        // 月（2 位）
        buf[6] = b'0' + (m % 10) as u8;
        buf[5] = b'0' + (m / 10) as u8;
        buf[4] = b'-';

        // 年（4 位）
        let mut v = y;

        buf[3] = b'0' + (v % 10) as u8; v /= 10;
        buf[2] = b'0' + (v % 10) as u8; v /= 10;
        buf[1] = b'0' + (v % 10) as u8; v /= 10;
        buf[0] = b'0' + (v % 10) as u8;

        Some(buf)
    }

    /// 扩展 ISO 日期：`[年]-[月2]-[日2]`
    ///
    /// - 总长 `N`，年字段宽 = `N - 6`
    /// - 年：可选负号 + 数字，补 `'0'`（ISO 扩展年份）
    /// - 月、日：各 2 位，依赖 `ymd()` 的规范性
    /// - 负号在最左；若年数字占满字段，无位放负号 → `None`
    ///
    /// # 范围
    ///
    /// - `N ∈ [7, 16]`
    ///   - `7`：年 1 位
    ///   - `16`：年 9 位数字 + 1 符号
    /// - 年支持负数（公元前）
    pub const fn to_iso_date_ext<const N: usize>(&self) -> Option<[u8; N]> {
        // 年字段宽 = N - 6，至少 1 位；最多 10 位（9 数字 + 1 符号）
        if N < 7 || N > 16 { return None; }

        let (y, m, d) = self.ymd();

        let mut buf = [0u8; N];
        let mut pos: usize = N;      // 下一个待写位置（从右往左）

        // 1. 日（2 位）
        pos -= 1; buf[pos] = b'0' + (d % 10) as u8;
        pos -= 1; buf[pos] = b'0' + (d / 10) as u8;

        // 2. '-' + 月
        pos -= 1; buf[pos] = b'-';
        pos -= 1; buf[pos] = b'0' + (m % 10) as u8;
        pos -= 1; buf[pos] = b'0' + (m / 10) as u8;

        // 3. '-'
        pos -= 1; buf[pos] = b'-';
        // 此时 pos == N - 6，即年字段右边界

        // 4. 年数字（从右往左，低位到高位）
        let neg = y < 0;
        // y 来源于毫秒时间戳，受 i64 毫秒范围约束，不可能到 i64::MIN
        let mut v = if neg { -y } else { y };

        loop {
            if pos == 0 { return None; }   // 先检查，再写入
            pos -= 1;
            buf[pos] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 { break; }
        }

        // 5. 补 '0' 到 buf[0]
        while pos > 0 {
            pos -= 1;
            buf[pos] = b'0';
        }

        // 6. 负号：替换 buf[0]
        if neg {
            if buf[0] != b'0' { return None; }   // 无位放负号
            buf[0] = b'-';
        }

        Some(buf)
    }







    /// 从紧凑日期 `YYYYMMDD` 构造（固定 8 字节）
    ///
    /// - 年：4 位无符号，`0000`–`9999`
    /// - 月：2 位，`01`–`12`
    /// - 日：2 位，`01`–`31`
    /// - 全部必须为 ASCII 数字
    /// - 月长、闰年差异由 `from_ymd` 规范化，严格校验靠往返
    ///
    /// 越界或非法 → `None`
    pub const fn from_compact_date(b: [u8; 8]) -> Option<Self> {
        // ===== 1. 日（buf[6], buf[7]）=====
        let d1 = b[7].wrapping_sub(b'0');
        if d1 > 9 { return None; }
        let d0 = b[6].wrapping_sub(b'0');
        if d0 > 9 { return None; }
        let d = (d0 as i64) * 10 + (d1 as i64);

        // ===== 2. 月（buf[4], buf[5]）=====
        let m1 = b[5].wrapping_sub(b'0');
        if m1 > 9 { return None; }
        let m0 = b[4].wrapping_sub(b'0');
        if m0 > 9 { return None; }
        let m = (m0 as i64) * 10 + (m1 as i64);

        // ===== 3. 年（buf[0..4]）=====
        let y3 = b[3].wrapping_sub(b'0'); if y3 > 9 { return None; }
        let y2 = b[2].wrapping_sub(b'0'); if y2 > 9 { return None; }
        let y1 = b[1].wrapping_sub(b'0'); if y1 > 9 { return None; }
        let y0 = b[0].wrapping_sub(b'0'); if y0 > 9 { return None; }
        let y = (((y0 as i64) * 10 + (y1 as i64)) * 10 + (y2 as i64)) * 10 + (y3 as i64);

        // ===== 4. 月、日范围 =====
        if m < 1 || m > 12 { return None; }
        if d < 1 || d > 31 { return None; }

        Some(Self::from_ymd(y, m, d))
    }

    pub const fn from_iso_date_ext<const N: usize>(b: [u8; N]) -> Option<Self> {
        if N < 5 { return None; }

        let mut pos: usize = N;   // 下一个待读位置（从右往左）

        // 1. 日（2 位）
        pos -= 1;
        let d1 = b[pos] as i64 - b'0' as i64; if d1 < 0 || d1 > 9 { return None; }
        pos -= 1;
        let d0 = b[pos] as i64 - b'0' as i64; if d0 < 0 || d0 > 9 { return None; }
        let d = d0 * 10 + d1;
        if d < 1 || d > 31 { return None; }

        // 2. 月（2 位）
        pos -= 1;
        let m1 = b[pos] as i64 - b'0' as i64; if m1 < 0 || m1 > 9 { return None; }
        pos -= 1;
        let m0 = b[pos] as i64 - b'0' as i64; if m0 < 0 || m0 > 9 { return None; }
        let m = m0 * 10 + m1;
        if m < 1 || m > 12 { return None; }

        // 3. 剩余 [0, pos) 是年：前导空格 + 可选负号 + 数字
        //    从左到右扫描剩余部分
        let yd = pos;   // 年字段宽度

        let mut i: usize = 0;
        while i < yd && b[i] == b' ' { i += 1; }   // 跳过前导空格

        let mut neg = false;
        if i < yd && b[i] == b'-' { neg = true; i += 1; }

        let mut y: i128 = 0;
        let mut digits: usize = 0;
        while i < yd {
            let c = b[i];
            if c < b'0' || c > b'9' { return None; }
            y = y * 10 + (c - b'0') as i128;
            digits += 1;
            if digits > 19 { return None; }   // 防 i128 溢出
            i += 1;
        }
        if digits == 0 { return None; }
        if neg { y = -y; }
        if y > i64::MAX as i128 || y < i64::MIN as i128 { return None; }

        Some(Self::from_ymd(y as i64, m, d))
    }
}