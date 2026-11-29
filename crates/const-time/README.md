# const-time

零依赖、全 `const` 的日期时间库。

和 `chrono`、`time` 这类库不同，`const-time` 从零设计，目标是**干净、快捷、可在编译期完成时间计算**：

- **零依赖**：只依赖 Rust 标准库，不引入 chrono / time / num-traits。
- **全 const**：构造、字段读取、运算、格式化基本都是 `const fn`，可写进 `const` 常量。
- **时区即类型**：时区是 const 泛型参数 `DateTime<const OFFSET: i64>`，编译期保证时区正确，运行时零开销。
- **单一 i64 存储**：内部就是一个毫秒整数，基准点为 `2000-03-01 00:00:00.000`（当地时区），拷贝即赋值。
- **物理时间与历法时间分离**：`Duration`（毫秒，精确）与 `Period`（年月，粗略）各司其职，避免"一个月等于多少秒"的歧义。

## 安装

```toml
[dependencies]
const-time = "0.1"
```

## 快速上手

```rust
use const_time::{BeijingDateTime, Duration, Period, Timezone, UtcDateTime};

// 1) 绝对时间
let dt = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30).s(15).ms(500);
assert_eq!(dt.ymd_hms(), (2026, 7, 11, 14, 30, 15, 500));
assert_eq!(dt.to_iso_string(), "2026-07-11T14:30:15.500+08:00");

// 2) 编译期常量
const D: BeijingDateTime = BeijingDateTime::from_ymd(2026, 7, 11);
const LATER: BeijingDateTime = D.add(Duration::from_days(5));
const DIFF: Duration = LATER.diff(D);
assert_eq!(DIFF.as_days(), 5);

// 3) 历法偏移（月长不固定，可能 ±3 天）
let next = D + Period::from_months(3);
assert_eq!(next.to_date_string(), "2026-10-11");

// 4) 时区转换
let utc: UtcDateTime = dt.to_timezone();
assert_eq!(utc.hour(), 6); // 北京 14:00 → UTC 06:00
assert_eq!(Timezone::BEIJING, 8 * 3600 * 1000);

// 5) 区间 [start, end)
use const_time::TimeRange;
let r = TimeRange::new(D, D.add(Duration::from_days(1)));
assert!(r.contains(D));
assert!(!r.contains(D.add(Duration::from_days(1))));
```

## 类型一览

| 类型 | 含义 | 内部表示 |
| --- | --- | --- |
| `DateTime<OFFSET>` | 时间点 | `Duration`（毫秒，相对 2000-03-01） |
| `Duration` | 精确时长 | `i64` 毫秒 |
| `Period` | 粗略时段 | `i64` 月数 |
| `TimeRange<OFFSET>` | 左闭右开区间 | 两个 `DateTime` |
| `Timezone` | 时区偏移常量 | `i64` 毫秒 |

常用别名：`BeijingDateTime` / `UtcDateTime` / `BeijingTimeRange` / `UtcTimeRange`，以及 `BEIJING_OFFSET_MS`。

## 设计约定

- 构造与取值用全写：`from_ymd` / `from_millis` / `as_days`
- 链式偏移用 SI 单位符号：`.d()` `.h()` `.min()` `.s()` `.ms()`，以及历法的 `.y()` `.m()`
- 月份穿越按 400 年周期精确计算，含闰年规则；`cross()` 属"粗略"偏移，可能有 ±3 天误差
- 支持 `+`/`-` 运算符重载、`Sum`、const 比较（`lt` / `le` / `eq`）

## 许可

MIT
