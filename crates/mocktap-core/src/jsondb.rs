use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{MocktapError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionSummary {
    pub name: String,
    pub kind: String,
    pub count: usize,
}

#[derive(Debug, Clone)]
pub struct JsonDbResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
    pub mutated: bool,
}

/// Sans-IO drop-in `json-server` engine backed by an in-memory JSON object.
#[derive(Debug, Clone)]
pub struct JsonDb {
    data: Map<String, Value>,
    read_only: bool,
}

impl JsonDb {
    pub fn from_str(input: &str, read_only: bool) -> Result<Self> {
        let val: Value = serde_json::from_str(input)?;
        let data = val
            .as_object()
            .ok_or_else(|| {
                MocktapError::InvalidDb("db.json root must be a JSON object".to_string())
            })?
            .clone();
        Ok(Self { data, read_only })
    }

    pub fn from_file(path: impl AsRef<Path>, read_only: bool) -> Result<Self> {
        let path_ref = path.as_ref();
        let content = std::fs::read_to_string(path_ref).map_err(|source| MocktapError::Io {
            path: path_ref.display().to_string(),
            source,
        })?;
        Self::from_str(&content, read_only)
    }

    pub fn reload_from_str(&mut self, input: &str) -> Result<()> {
        let parsed = Self::from_str(input, self.read_only)?;
        self.data = parsed.data;
        Ok(())
    }

    pub fn to_pretty_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&Value::Object(
            self.data.clone(),
        ))?)
    }

    /// Atomically persists the database back to disk using a temporary file in the same directory.
    pub fn write_to_file_atomic(&self, path: impl AsRef<Path>) -> Result<()> {
        let target = path.as_ref();
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let file_name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("db.json");
        let tmp_path = parent.join(format!(".{file_name}.mocktap.tmp.{}", std::process::id()));

        let content = self.to_pretty_json()?;
        std::fs::write(&tmp_path, content).map_err(|source| MocktapError::Io {
            path: tmp_path.display().to_string(),
            source,
        })?;

        std::fs::rename(&tmp_path, target).map_err(|source| MocktapError::Io {
            path: target.display().to_string(),
            source,
        })?;
        Ok(())
    }

    pub fn collections(&self) -> Vec<CollectionSummary> {
        self.data
            .iter()
            .map(|(name, val)| match val {
                Value::Array(arr) => CollectionSummary {
                    name: name.clone(),
                    kind: "array".into(),
                    count: arr.len(),
                },
                Value::Object(_) => CollectionSummary {
                    name: name.clone(),
                    kind: "object".into(),
                    count: 1,
                },
                _ => CollectionSummary {
                    name: name.clone(),
                    kind: "value".into(),
                    count: 1,
                },
            })
            .collect()
    }

    pub fn handle_request(
        &mut self,
        method: &str,
        raw_path: &str,
        query: &BTreeMap<String, String>,
        body: Option<Value>,
    ) -> JsonDbResponse {
        let method_upper = method.to_ascii_uppercase();
        let path_only = raw_path.split('?').next().unwrap_or(raw_path);
        let segments: Vec<&str> = path_only
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();

        if self.read_only && matches!(method_upper.as_str(), "POST" | "PUT" | "PATCH" | "DELETE") {
            return json_resp(
                403,
                serde_json::json!({ "error": "Database is running in --read-only mode" }),
                false,
            );
        }

        // Root index (`GET /`) returns collection metadata
        if segments.is_empty() {
            if method_upper == "GET" {
                let mut index = Map::new();
                for col in self.collections() {
                    index.insert(
                        col.name,
                        serde_json::json!({ "kind": col.kind, "count": col.count }),
                    );
                }
                return json_resp(200, Value::Object(index), false);
            }
            return json_resp(
                405,
                serde_json::json!({ "error": "Method Not Allowed" }),
                false,
            );
        }

        // Full database dump (`GET /db`) compatible with json-server
        if segments.len() == 1 && segments[0] == "db" && !self.data.contains_key("db") {
            if method_upper == "GET" {
                return json_resp(200, Value::Object(self.data.clone()), false);
            }
            return json_resp(
                405,
                serde_json::json!({ "error": "Method Not Allowed" }),
                false,
            );
        }

        let collection_name = segments[0];
        let item_id = segments.get(1).copied();

        if segments.len() > 2 {
            return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
        }

        let Some(resource) = self.data.get(collection_name) else {
            return json_resp(
                404,
                serde_json::json!({ "error": format!("Collection '{}' not found", collection_name) }),
                false,
            );
        };

        // Singleton object resource (e.g. `/profile`)
        if resource.is_object() {
            if item_id.is_some() {
                return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
            }
            return self.handle_singleton(&method_upper, collection_name, body);
        }

        if !resource.is_array() {
            return if method_upper == "GET" && item_id.is_none() {
                json_resp(200, resource.clone(), false)
            } else {
                json_resp(
                    405,
                    serde_json::json!({ "error": "Method Not Allowed" }),
                    false,
                )
            };
        }

        match (method_upper.as_str(), item_id) {
            ("GET", None) => self.list_collection(collection_name, query),
            ("GET", Some(id)) => self.get_item(collection_name, id),
            ("POST", None) => self.create_item(collection_name, body),
            ("PUT", Some(id)) => self.replace_item(collection_name, id, body),
            ("PATCH", Some(id)) => self.patch_item(collection_name, id, body),
            ("DELETE", Some(id)) => self.delete_item(collection_name, id),
            ("HEAD", None) => {
                let mut r = self.list_collection(collection_name, query);
                r.body = Value::Null;
                r
            }
            _ => json_resp(
                405,
                serde_json::json!({ "error": "Method Not Allowed" }),
                false,
            ),
        }
    }

    fn handle_singleton(
        &mut self,
        method: &str,
        name: &str,
        body: Option<Value>,
    ) -> JsonDbResponse {
        match method {
            "GET" => json_resp(200, self.data[name].clone(), false),
            "PUT" => {
                let Some(new_val @ Value::Object(_)) = body else {
                    return json_resp(
                        400,
                        serde_json::json!({ "error": "JSON object body required" }),
                        false,
                    );
                };
                self.data.insert(name.to_string(), new_val.clone());
                json_resp(200, new_val, true)
            }
            "PATCH" => {
                let Some(Value::Object(patch_map)) = body else {
                    return json_resp(
                        400,
                        serde_json::json!({ "error": "JSON object body required" }),
                        false,
                    );
                };
                if let Some(Value::Object(existing)) = self.data.get_mut(name) {
                    for (k, v) in patch_map {
                        existing.insert(k, v);
                    }
                    let updated = Value::Object(existing.clone());
                    return json_resp(200, updated, true);
                }
                json_resp(404, serde_json::json!({ "error": "Not Found" }), false)
            }
            _ => json_resp(
                405,
                serde_json::json!({ "error": "Method Not Allowed" }),
                false,
            ),
        }
    }

    fn list_collection(
        &self,
        collection_name: &str,
        query: &BTreeMap<String, String>,
    ) -> JsonDbResponse {
        let items = self.data[collection_name]
            .as_array()
            .cloned()
            .unwrap_or_default();

        // 1. Full-text search (`?q=...`)
        let mut filtered: Vec<Value> = if let Some(q) = query.get("q") {
            let needle = q.to_ascii_lowercase();
            items
                .into_iter()
                .filter(|item| value_contains_text(item, &needle))
                .collect()
        } else {
            items
        };

        // 2. Field filtering (`?author=alice`, `?views_gte=100`, `?author.name=alice`, etc.)
        for (k, expected) in query {
            if is_reserved_query_param(k) {
                continue;
            }
            filtered.retain(|item| match_filter(item, k, expected));
        }

        let total_count = filtered.len();

        // 3. Sorting (`?_sort=views&_order=desc` or multi-field `?_sort=author,views&_order=asc,desc`)
        if let Some(sort_param) = query.get("_sort") {
            let fields: Vec<&str> = sort_param
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let orders: Vec<bool> = query
                .get("_order")
                .map(|o| {
                    o.split(',')
                        .map(|s| s.trim().eq_ignore_ascii_case("desc"))
                        .collect()
                })
                .unwrap_or_default();

            filtered.sort_by(|a, b| {
                for (i, field) in fields.iter().enumerate() {
                    let desc = orders.get(i).copied().unwrap_or(false);
                    let ord =
                        compare_json_values(lookup_dot_path(a, field), lookup_dot_path(b, field));
                    let directed = if desc { ord.reverse() } else { ord };
                    if directed != Ordering::Equal {
                        return directed;
                    }
                }
                Ordering::Equal
            });
        }

        // 4. Pagination (`?_page=1&_limit=10` or `?_start=0&_end=10`)
        let mut headers = BTreeMap::new();
        headers.insert("X-Total-Count".into(), total_count.to_string());
        headers.insert(
            "Access-Control-Expose-Headers".into(),
            "X-Total-Count".into(),
        );

        let paged = if let Some(page_str) = query.get("_page") {
            let page = page_str.parse::<usize>().unwrap_or(1).max(1);
            let limit = query
                .get("_limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(10);
            let start = (page - 1).saturating_mul(limit);
            filtered.into_iter().skip(start).take(limit).collect()
        } else if query.contains_key("_start")
            || query.contains_key("_end")
            || query.contains_key("_limit")
        {
            let start = query
                .get("_start")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            if let Some(end) = query.get("_end").and_then(|s| s.parse::<usize>().ok()) {
                let take_n = end.saturating_sub(start);
                filtered.into_iter().skip(start).take(take_n).collect()
            } else if let Some(limit) = query.get("_limit").and_then(|s| s.parse::<usize>().ok()) {
                filtered.into_iter().skip(start).take(limit).collect()
            } else {
                filtered.into_iter().skip(start).collect()
            }
        } else {
            filtered
        };

        JsonDbResponse {
            status: 200,
            headers,
            body: Value::Array(paged),
            mutated: false,
        }
    }

    fn get_item(&self, collection_name: &str, id: &str) -> JsonDbResponse {
        let Some(arr) = self.data.get(collection_name).and_then(Value::as_array) else {
            return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
        };
        if let Some(item) = arr.iter().find(|item| item_has_id(item, id)) {
            json_resp(200, item.clone(), false)
        } else {
            json_resp(404, serde_json::json!({ "error": "Not Found" }), false)
        }
    }

    fn create_item(&mut self, collection_name: &str, body: Option<Value>) -> JsonDbResponse {
        let Some(Value::Object(mut obj)) = body else {
            return json_resp(
                400,
                serde_json::json!({ "error": "JSON object body required" }),
                false,
            );
        };
        let Some(arr) = self
            .data
            .get_mut(collection_name)
            .and_then(Value::as_array_mut)
        else {
            return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
        };

        if !obj.contains_key("id") || obj.get("id").is_some_and(Value::is_null) {
            let next_id = arr
                .iter()
                .filter_map(|item| item.get("id").and_then(Value::as_i64))
                .max()
                .unwrap_or(0)
                + 1;
            obj.insert("id".into(), Value::Number(next_id.into()));
        }

        let created_id = id_to_string(obj.get("id"));
        let created = Value::Object(obj);
        arr.push(created.clone());

        let mut headers = BTreeMap::new();
        if let Some(id_str) = created_id {
            headers.insert("Location".into(), format!("/{collection_name}/{id_str}"));
        }

        JsonDbResponse {
            status: 201,
            headers,
            body: created,
            mutated: true,
        }
    }

    fn replace_item(
        &mut self,
        collection_name: &str,
        id: &str,
        body: Option<Value>,
    ) -> JsonDbResponse {
        let Some(Value::Object(mut obj)) = body else {
            return json_resp(
                400,
                serde_json::json!({ "error": "JSON object body required" }),
                false,
            );
        };
        let Some(arr) = self
            .data
            .get_mut(collection_name)
            .and_then(Value::as_array_mut)
        else {
            return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
        };

        let Some(existing) = arr.iter_mut().find(|item| item_has_id(item, id)) else {
            return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
        };

        // Preserve existing id type (integer vs string)
        if let Some(existing_id) = existing.get("id").cloned() {
            obj.insert("id".into(), existing_id);
        } else {
            obj.insert("id".into(), parse_id_value(id));
        }

        let replaced = Value::Object(obj);
        *existing = replaced.clone();
        json_resp(200, replaced, true)
    }

    fn patch_item(
        &mut self,
        collection_name: &str,
        id: &str,
        body: Option<Value>,
    ) -> JsonDbResponse {
        let Some(Value::Object(patch_map)) = body else {
            return json_resp(
                400,
                serde_json::json!({ "error": "JSON object body required" }),
                false,
            );
        };
        let Some(arr) = self
            .data
            .get_mut(collection_name)
            .and_then(Value::as_array_mut)
        else {
            return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
        };

        let Some(existing) = arr.iter_mut().find(|item| item_has_id(item, id)) else {
            return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
        };

        if let Some(existing_obj) = existing.as_object_mut() {
            for (k, v) in patch_map {
                if k != "id" {
                    existing_obj.insert(k, v);
                }
            }
            return json_resp(200, Value::Object(existing_obj.clone()), true);
        }

        json_resp(
            400,
            serde_json::json!({ "error": "Target record is not an object" }),
            false,
        )
    }

    fn delete_item(&mut self, collection_name: &str, id: &str) -> JsonDbResponse {
        let Some(arr) = self
            .data
            .get_mut(collection_name)
            .and_then(Value::as_array_mut)
        else {
            return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
        };

        let Some(pos) = arr.iter().position(|item| item_has_id(item, id)) else {
            return json_resp(404, serde_json::json!({ "error": "Not Found" }), false);
        };

        let removed = arr.remove(pos);
        json_resp(200, removed, true)
    }
}

fn json_resp(status: u16, body: Value, mutated: bool) -> JsonDbResponse {
    JsonDbResponse {
        status,
        headers: BTreeMap::new(),
        body,
        mutated,
    }
}

fn is_reserved_query_param(key: &str) -> bool {
    matches!(
        key,
        "q" | "_sort" | "_order" | "_page" | "_limit" | "_start" | "_end"
    )
}

fn item_has_id(item: &Value, target_id: &str) -> bool {
    match item.get("id") {
        Some(Value::String(s)) => s == target_id,
        Some(Value::Number(n)) => n.to_string() == target_id,
        _ => false,
    }
}

fn id_to_string(val: Option<&Value>) -> Option<String> {
    match val {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_id_value(id: &str) -> Value {
    if let Ok(n) = id.parse::<i64>() {
        Value::Number(n.into())
    } else {
        Value::String(id.to_string())
    }
}

fn lookup_dot_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for part in path.split('.') {
        current = current.as_object()?.get(part)?;
    }
    Some(current)
}

fn match_filter(item: &Value, key: &str, expected: &str) -> bool {
    if let Some(field) = key.strip_suffix("_gte") {
        let Some(actual) = lookup_dot_path(item, field) else {
            return false;
        };
        return compare_with_str(actual, expected).is_some_and(|o| o != Ordering::Less);
    }
    if let Some(field) = key.strip_suffix("_lte") {
        let Some(actual) = lookup_dot_path(item, field) else {
            return false;
        };
        return compare_with_str(actual, expected).is_some_and(|o| o != Ordering::Greater);
    }
    if let Some(field) = key.strip_suffix("_ne") {
        let Some(actual) = lookup_dot_path(item, field) else {
            return true;
        };
        return !value_equals_str(actual, expected);
    }
    if let Some(field) = key.strip_suffix("_like") {
        let Some(actual) = lookup_dot_path(item, field) else {
            return false;
        };
        let hay = value_as_search_str(actual).to_ascii_lowercase();
        return hay.contains(&expected.to_ascii_lowercase());
    }

    let Some(actual) = lookup_dot_path(item, key) else {
        return false;
    };
    value_equals_str(actual, expected)
}

fn value_equals_str(actual: &Value, expected: &str) -> bool {
    match actual {
        Value::String(s) => s == expected,
        Value::Number(n) => n.to_string() == expected,
        Value::Bool(b) => b.to_string() == expected,
        Value::Null => expected == "null",
        _ => false,
    }
}

fn compare_with_str(actual: &Value, expected: &str) -> Option<Ordering> {
    if let Some(n) = actual.as_f64()
        && let Ok(e) = expected.parse::<f64>()
    {
        return n.partial_cmp(&e);
    }
    if let Some(s) = actual.as_str() {
        return Some(s.cmp(expected));
    }
    None
}

fn value_as_search_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn value_contains_text(value: &Value, needle_lower: &str) -> bool {
    match value {
        Value::String(s) => s.to_ascii_lowercase().contains(needle_lower),
        Value::Number(n) => n.to_string().contains(needle_lower),
        Value::Bool(b) => b.to_string().contains(needle_lower),
        Value::Array(arr) => arr.iter().any(|v| value_contains_text(v, needle_lower)),
        Value::Object(map) => map.values().any(|v| value_contains_text(v, needle_lower)),
        Value::Null => false,
    }
}

fn compare_json_values(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(va), Some(vb)) => match (va.as_f64(), vb.as_f64()) {
            (Some(na), Some(nb)) => na.partial_cmp(&nb).unwrap_or(Ordering::Equal),
            _ => value_as_search_str(va).cmp(&value_as_search_str(vb)),
        },
    }
}
