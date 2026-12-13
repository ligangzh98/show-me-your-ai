//! 严格整数 JSON 契约的 serde 适配。
//!
//! [`strict_int`] 可直接用于 `#[serde(with = "...")]`：
//! - 反序列化拒绝一切非整数 JSON number（`visit_f64` 直接 `Err`，包括 `1.0`）；
//! - 序列化对 `|v| > 2^53` 的 `i64` / `u64` 报 `Err`（Python/JS 双精度安全）。

pub mod strict_int {
    use std::fmt;
    use std::marker::PhantomData;

    use serde::de::{self, Deserializer, Error as DeError, Visitor};
    use serde::ser::{Error as SerError, Serializer};

    /// 世界量整数允许的最大绝对值：2^53（Python/JS 双精度安全边界）。
    pub const MAX_SAFE_INT: i64 = 1 << 53;

    /// 可走严格整数通道的数值类型（`i64` / `u64`）。
    pub trait StrictInt: Copy {
        /// 转为公共中间表示，做 ±2^53 边界检查。
        fn to_i128(self) -> i128;
        /// 从中间表示还原；值不落在目标类型内时返回 `None`。
        fn from_i128(v: i128) -> Option<Self>;
        /// 按目标类型写出 JSON 整数。
        fn write_json<S: Serializer>(self, serializer: S) -> Result<S::Ok, S::Error>;
    }

    impl StrictInt for i64 {
        fn to_i128(self) -> i128 {
            self as i128
        }
        fn from_i128(v: i128) -> Option<Self> {
            i64::try_from(v).ok()
        }
        fn write_json<S: Serializer>(self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_i64(self)
        }
    }

    impl StrictInt for u64 {
        fn to_i128(self) -> i128 {
            self as i128
        }
        fn from_i128(v: i128) -> Option<Self> {
            u64::try_from(v).ok()
        }
        fn write_json<S: Serializer>(self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_u64(self)
        }
    }

    /// `|v| <= 2^53` 边界检查。
    pub(crate) fn within_bound(n: i128) -> bool {
        let max = MAX_SAFE_INT as i128;
        (-max..=max).contains(&n)
    }

    /// `#[serde(with)]` 序列化入口：`|v| > 2^53` 报 `Err`。
    pub fn serialize<T: StrictInt, S: Serializer>(
        value: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let n = value.to_i128();
        if !within_bound(n) {
            return Err(SerError::custom(format_args!(
                "world integer {n} exceeds ±2^53 bound"
            )));
        }
        value.write_json(serializer)
    }

    /// `#[serde(with)]` 反序列化入口：只接受 ±2^53 内的整数 JSON number。
    pub fn deserialize<'de, D: Deserializer<'de>, T: StrictInt>(
        deserializer: D,
    ) -> Result<T, D::Error> {
        struct StrictVisitor<T>(PhantomData<T>);

        fn convert<T: StrictInt, E: de::Error>(n: i128) -> Result<T, E> {
            if !within_bound(n) {
                return Err(DeError::custom(format_args!(
                    "world integer {n} exceeds ±2^53 bound"
                )));
            }
            T::from_i128(n)
                .ok_or_else(|| DeError::custom(format_args!("integer {n} out of range for target")))
        }

        impl<'de, T: StrictInt> Visitor<'de> for StrictVisitor<T> {
            type Value = T;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an integer JSON number within ±2^53 (floats forbidden)")
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<T, E> {
                convert(v as i128)
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<T, E> {
                convert(v as i128)
            }

            fn visit_f64<E: de::Error>(self, v: f64) -> Result<T, E> {
                // 浮点 JSON number 一律拒绝，包括数学上为整数的 1.0
                Err(DeError::custom(format_args!(
                    "floating-point JSON number forbidden: {v}"
                )))
            }
        }

        deserializer.deserialize_any(StrictVisitor(PhantomData))
    }

    /// `Option<u64>` 字段的严格通道：
    /// `None` → JSON `null`；`Some(v)` 走与 [`serialize`] / [`deserialize`] 相同的整数契约。
    pub mod opt_u64 {
        use std::fmt;

        use serde::de::{self, Deserializer, Visitor};
        use serde::ser::{Error as SerError, Serializer};

        /// `#[serde(with)]` 序列化入口。
        pub fn serialize<S: Serializer>(
            value: &Option<u64>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match value {
                None => serializer.serialize_none(),
                Some(v) => {
                    let n = *v as i128;
                    if !super::within_bound(n) {
                        return Err(SerError::custom(format_args!(
                            "world integer {n} exceeds ±2^53 bound"
                        )));
                    }
                    serializer.serialize_some(v)
                }
            }
        }

        /// `#[serde(with)]` 反序列化入口：只接受 `null` 或 ±2^53 内的整数 JSON number。
        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<u64>, D::Error> {
            struct OptVisitor;

            impl<'de> Visitor<'de> for OptVisitor {
                type Value = Option<u64>;

                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("null or an integer JSON number within ±2^53")
                }

                fn visit_none<E: de::Error>(self) -> Result<Option<u64>, E> {
                    Ok(None)
                }

                fn visit_unit<E: de::Error>(self) -> Result<Option<u64>, E> {
                    Ok(None)
                }

                fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Option<u64>, D2::Error> {
                    super::deserialize(d).map(Some)
                }
            }

            deserializer.deserialize_option(OptVisitor)
        }
    }

    /// `Vec<u64>` 字段（如 `CommandKind` 的实体寻址选择集 `units`）的严格通道：
    /// 元素逐个走与 [`serialize`] / [`deserialize`] 相同的 ±2^53 整数契约（浮点一律拒）。
    pub mod vec_u64 {
        use std::fmt;

        use serde::de::{Deserialize, Deserializer, SeqAccess, Visitor};
        use serde::ser::{SerializeSeq, Serializer};

        /// 元素包装：复用 [`super::serialize`] / [`super::deserialize`] 单值契约。
        struct Element(u64);

        impl serde::Serialize for Element {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                super::serialize(&self.0, serializer)
            }
        }

        impl<'de> Deserialize<'de> for Element {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                super::deserialize(deserializer).map(Element)
            }
        }

        /// `#[serde(with)]` 序列化入口：JSON 整数数组，元素逐个 ±2^53 检查。
        pub fn serialize<S: Serializer>(value: &Vec<u64>, serializer: S) -> Result<S::Ok, S::Error> {
            let mut seq = serializer.serialize_seq(Some(value.len()))?;
            for &v in value {
                seq.serialize_element(&Element(v))?;
            }
            seq.end()
        }

        /// `#[serde(with)]` 反序列化入口：JSON 整数数组，元素逐个严格整数契约。
        /// （键缺失由字段级 `#[serde(default)]` 兜成空 Vec；显式 `null` 不属本通道契约。）
        pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u64>, D::Error> {
            struct VecVisitor;

            impl<'de> Visitor<'de> for VecVisitor {
                type Value = Vec<u64>;

                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a sequence of integer JSON numbers within ±2^53")
                }

                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u64>, A::Error> {
                    let mut out = Vec::new();
                    while let Some(Element(v)) = seq.next_element::<Element>()? {
                        out.push(v);
                    }
                    Ok(out)
                }
            }

            deserializer.deserialize_seq(VecVisitor)
        }
    }
}
