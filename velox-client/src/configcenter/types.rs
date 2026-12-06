//! config 契约类型（整读为 `{key: value}`，JSON 值原样保真）。

use std::collections::BTreeMap;

/// namespace 整读结果（`GET /api/v1/config/{ns}`）。
pub type NamespaceValues = BTreeMap<String, serde_json::Value>;
