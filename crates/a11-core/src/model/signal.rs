// 信号状态枚举（6色）。移植自 bridge/src/signal.rs。
// 编码 = 严重度，数字越小越严重：红(0) > 黄(1) > 黑(2) > 蓝(3) > 绿(4) > 白(5)
// 通行规则：sig > 1 通行，sig <= 1 拦截。综合信号取 min（最严重项）。

/// 信号状态：编码即严重度，数字越小越严重。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum SignalStatus {
    /// 红(0)：否定 / 未验证 / 阻塞。内部检查起点。
    Red = 0,
    /// 黄(1)：警告 / 风险，需核实。
    Yellow = 1,
    /// 黑(2)：退场 / 触及不到 / 已关闭 / 超前完成。
    Black = 2,
    /// 蓝(3)：告知 / 参考，非强制。
    Blue = 3,
    /// 绿(4)：确认 / 安全，已达成。
    Green = 4,
    /// 白(5)：平常 / 无过 / 无需关注。视觉起点。
    White = 5,
}

impl SignalStatus {
    #[inline]
    pub fn severity(self) -> u8 {
        self as u8
    }

    /// 是否通行：黑（含）及以下，即 sig > 1。
    #[inline]
    pub fn is_passable(self) -> bool {
        self > SignalStatus::Yellow
    }

    /// 是否拦截：红或黄。
    #[inline]
    pub fn is_blocking(self) -> bool {
        !self.is_passable()
    }

    /// 综合信号：取最严重项（min）。
    pub fn most_severe(signals: &[SignalStatus]) -> SignalStatus {
        signals.iter().copied().min().unwrap_or(SignalStatus::White)
    }
}

/// 带信号状态的泛型容器。
#[derive(Debug, Clone)]
pub struct Marked<T> {
    pub value: T,
    pub status: SignalStatus,
}

impl<T> Marked<T> {
    pub fn new(value: T, status: SignalStatus) -> Self {
        Self { value, status }
    }

    pub fn error(value: T) -> Self {
        Self::new(value, SignalStatus::Red)
    }

    pub fn warn(value: T) -> Self {
        Self::new(value, SignalStatus::Yellow)
    }

    pub fn end(value: T) -> Self {
        Self::new(value, SignalStatus::Black)
    }

    pub fn info(value: T) -> Self {
        Self::new(value, SignalStatus::Blue)
    }

    pub fn ok(value: T) -> Self {
        Self::new(value, SignalStatus::Green)
    }

    pub fn normal(value: T) -> Self {
        Self::new(value, SignalStatus::White)
    }

    pub fn is_passable(&self) -> bool {
        self.status.is_passable()
    }

    pub fn is_blocking(&self) -> bool {
        self.status.is_blocking()
    }

    /// Option → Marked：None 用 fallback 填充并标记红；Some 状态由业务指定。
    pub fn from_opt(
        opt: Option<T>,
        fallback: impl FnOnce() -> T,
        some_status: SignalStatus,
    ) -> Self {
        match opt {
            Some(v) => Self::new(v, some_status),
            None => Self::error(fallback()),
        }
    }
}

impl<T> PartialEq for Marked<T> {
    fn eq(&self, other: &Self) -> bool {
        self.status == other.status
    }
}

impl<T> Eq for Marked<T> {}

impl<T> PartialOrd for Marked<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> Ord for Marked<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.status.cmp(&other.status)
    }
}

pub type MarkedStr = Marked<String>;

#[cfg(test)]
mod signal_tests {
    use super::*;

    #[test]
    fn enum_encoding_is_severity_order() {
        assert_eq!(SignalStatus::Red    as u8, 0);
        assert_eq!(SignalStatus::Yellow as u8, 1);
        assert_eq!(SignalStatus::Black  as u8, 2);
        assert_eq!(SignalStatus::Blue   as u8, 3);
        assert_eq!(SignalStatus::Green  as u8, 4);
        assert_eq!(SignalStatus::White  as u8, 5);
    }

    #[test]
    fn severity_matches_encoding() {
        assert_eq!(SignalStatus::Red.severity(), 0);
        assert_eq!(SignalStatus::White.severity(), 5);
    }

    #[test]
    fn ord_follows_encoding() {
        assert!(SignalStatus::Red < SignalStatus::Yellow);
        assert!(SignalStatus::Yellow < SignalStatus::Black);
        assert!(SignalStatus::Black < SignalStatus::Blue);
        assert!(SignalStatus::Blue < SignalStatus::Green);
        assert!(SignalStatus::Green < SignalStatus::White);
    }

    #[test]
    fn is_passable_boundary() {
        assert!(!SignalStatus::Red.is_passable());
        assert!(!SignalStatus::Yellow.is_passable());
        assert!(SignalStatus::Black.is_passable());
        assert!(SignalStatus::Blue.is_passable());
        assert!(SignalStatus::Green.is_passable());
        assert!(SignalStatus::White.is_passable());
    }

    #[test]
    fn is_blocking_is_negation_of_passable() {
        for s in [
            SignalStatus::Red,
            SignalStatus::Yellow,
            SignalStatus::Black,
            SignalStatus::Blue,
            SignalStatus::Green,
            SignalStatus::White,
        ] {
            assert_eq!(s.is_blocking(), !s.is_passable());
        }
    }

    #[test]
    fn most_severe_picks_min() {
        let signals = [
            SignalStatus::White,
            SignalStatus::Green,
            SignalStatus::Yellow,
            SignalStatus::White,
        ];
        assert_eq!(SignalStatus::most_severe(&signals), SignalStatus::Yellow);
    }

    #[test]
    fn most_severe_empty_is_white() {
        let empty: [SignalStatus; 0] = [];
        assert_eq!(SignalStatus::most_severe(&empty), SignalStatus::White);
    }

    #[test]
    fn most_severe_all_white_is_white() {
        let signals = [SignalStatus::White; 6];
        assert_eq!(SignalStatus::most_severe(&signals), SignalStatus::White);
    }

    #[test]
    fn most_severe_red_wins() {
        let signals = [
            SignalStatus::White,
            SignalStatus::Green,
            SignalStatus::Red,
            SignalStatus::Blue,
        ];
        assert_eq!(SignalStatus::most_severe(&signals), SignalStatus::Red);
    }

    #[test]
    fn six_methods_map_to_six_colors() {
        assert_eq!(Marked::<i32>::error(1).status, SignalStatus::Red);
        assert_eq!(Marked::<i32>::warn(1).status,  SignalStatus::Yellow);
        assert_eq!(Marked::<i32>::end(1).status,   SignalStatus::Black);
        assert_eq!(Marked::<i32>::info(1).status,  SignalStatus::Blue);
        assert_eq!(Marked::<i32>::ok(1).status,    SignalStatus::Green);
        assert_eq!(Marked::<i32>::normal(1).status,SignalStatus::White);
    }

    #[test]
    fn eq_compares_only_status() {
        let a = Marked::new(1, SignalStatus::Red);
        let b = Marked::new(2, SignalStatus::Red);
        let c = Marked::new(1, SignalStatus::Green);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn ord_compares_only_status() {
        let red   = Marked::new("x", SignalStatus::Red);
        let white = Marked::new("y", SignalStatus::White);
        assert!(red < white);
        assert!(white > red);
    }

    #[test]
    fn eq_and_ord_are_consistent() {
        let a = Marked::new(1, SignalStatus::Blue);
        let b = Marked::new(2, SignalStatus::Blue);
        let c = Marked::new(1, SignalStatus::Green);
        assert_eq!(a.cmp(&b), std::cmp::Ordering::Equal);
        assert_eq!(a, b);
        assert_ne!(a.cmp(&c), std::cmp::Ordering::Equal);
        assert_ne!(a, c);
    }

    #[test]
    fn from_opt_some_uses_given_status() {
        let m = Marked::<String>::from_opt(
            Some("hello".into()),
            || "fallback".into(),
            SignalStatus::White,
        );
        assert_eq!(m.value, "hello");
        assert_eq!(m.status, SignalStatus::White);
    }

    #[test]
    fn from_opt_none_uses_fallback_and_red() {
        let m = Marked::<String>::from_opt(
            None,
            || "fallback".into(),
            SignalStatus::White,
        );
        assert_eq!(m.value, "fallback");
        assert_eq!(m.status, SignalStatus::Red);
    }

    #[test]
    fn from_opt_some_can_be_red() {
        let m = Marked::<String>::from_opt(
            Some("张三".into()),
            || "未知".into(),
            SignalStatus::Red,
        );
        assert_eq!(m.value, "张三");
        assert_eq!(m.status, SignalStatus::Red);
    }

    #[test]
    fn from_opt_no_business_assumption_on_empty_string() {
        let m = Marked::<String>::from_opt(
            Some("".into()),
            || "fallback".into(),
            SignalStatus::White,
        );
        assert_eq!(m.value, "");
        assert_eq!(m.status, SignalStatus::White);
    }

    #[test]
    fn marked_passable_delegates_to_status() {
        assert!(!Marked::<i32>::error(1).is_passable());
        assert!(!Marked::<i32>::warn(1).is_passable());
        assert!(Marked::<i32>::end(1).is_passable());
        assert!(Marked::<i32>::info(1).is_passable());
        assert!(Marked::<i32>::ok(1).is_passable());
        assert!(Marked::<i32>::normal(1).is_passable());
    }
}
