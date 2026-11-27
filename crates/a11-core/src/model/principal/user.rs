//! id/user.rs
//!
//! 用户
//!
//! 用户的 `id` 是 `Id<OFFSET_MS>`（kind = User），时区由泛型 `OFFSET_MS` 保证。
//!
//! # PANGU
//!
//! `time == 0` 的 User 是 PANGU（系统内置 0 号用户，可登录）。
//!
//! # 身份证
//!
//! 身份证（`IdCard`）不再派生 ID，而是独立属性（见 `users.id_card` 字段）。

use serde::{Deserialize, Serialize};

use crate::id::Id;
use crate::time::Timezone;

// ============================================================
// 北京时间别名
// ============================================================

/// 北京时间用户
pub type BeijingUser = User<{ Timezone::BEIJING }>;

// ============================================================
// User
// ============================================================

/// 用户
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct User<const OFFSET_MS: i64> {
    /// 主键（kind = User，time 是注册时刻；`time == 0` 表示 PANGU）
    pub id: Id<OFFSET_MS>,
    /// 姓名
    pub name: String,
    /// 电话
    pub phone: String,
    /// 企业邮箱
    pub email: String,
}

impl<const OFFSET_MS: i64> User<OFFSET_MS> {
    /// 构造
    pub const fn new(
        id: Id<OFFSET_MS>,
        name: String,
        phone: String,
        email: String,
    ) -> Self {
        Self { id, name, phone, email }
    }

    /// 取 id
    pub const fn id(&self) -> Id<OFFSET_MS> {
        self.id
    }

    /// 是否 PANGU（kind = User 且 time = 0）
    pub fn is_pangu(&self) -> bool {
        self.id.is_pangu()
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{IdKind, TimeId};

    const U: i64 = Timezone::BEIJING;

    fn make_user(time: i64, name: &str) -> User<U> {
        let id = TimeId::<U>::new(time).to_id(IdKind::User);
        User::new(id, name.to_string(), "13800000000".to_string(), "a@b.com".to_string())
    }

    #[test]
    fn test_new() {
        let u = make_user(1000, "张三");
        assert_eq!(u.id().kind(), Some(IdKind::User));
        assert_eq!(u.id().time().as_i64(), 1000);
        assert_eq!(u.name, "张三");
        assert!(!u.is_pangu());
    }

    #[test]
    fn test_pangu() {
        let u = make_user(0, "PANGU");
        assert!(u.is_pangu());
    }

    #[test]
    fn test_beijing_alias() {
        let id = TimeId::<U>::new(1000).to_id(IdKind::User);
        let a: BeijingUser =
            BeijingUser::new(id, "张三".into(), "1".into(), "a@b.com".into());
        let b: User<U> =
            User::new(id, "张三".into(), "1".into(), "a@b.com".into());
        assert_eq!(a, b);
    }

    #[test]
    fn test_serialize() {
        let u = make_user(1000, "张三");
        let json = serde_json::to_string(&u).unwrap();
        let back: User<U> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, u);
    }

    #[test]
    fn test_serialize_layout() {
        let u = make_user(1000, "张三");
        let json = serde_json::to_string(&u).unwrap();
        // id 是 transparent i64
        let expected = format!(
            r#"{{"id":{},"name":"张三","phone":"13800000000","email":"a@b.com"}}"#,
            u.id().as_i64()
        );
        assert_eq!(json, expected);
    }
}