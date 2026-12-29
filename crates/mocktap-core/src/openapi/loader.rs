use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};

use crate::error::{MocktapError, Result};
use crate::openapi::router::CompiledRouter;
use crate::openapi::{
    AdditionalProperties, HeaderSpec, MediaTypeSpec, OpenApiSpec, OpenApiVersion, Operation,
    ParamLocation, Parameter, RequestBodySpec, ResponseSpec, Schema, SchemaType,
};

const HTTP_METHODS: &[&str] = &[
    "get", "post", "put", "patch", "delete", "head", "options", "trace",
];
const MAX_REF_DEPTH: usize = 32;

pub fn load_spec_from_file(path: impl AsRef<Path>) -> Result<OpenApiSpec> {
    let path_ref = path.as_ref();
    let content = std::fs::read_to_string(path_ref).map_err(|source| MocktapError::Io {
        path: path_ref.display().to_string(),
        source,
    })?;
    load_spec_from_str(&content)
}

pub fn load_spec_from_str(input: &str) -> Result<OpenApiSpec> {
    let root = parse_json_or_yaml(input)?;
    let obj = root
        .as_object()
        .ok_or_else(|| MocktapError::InvalidSpec("root document must be an object".into()))?;

    let version_str = obj
        .get("openapi")
        .and_then(Value::as_str)
        .ok_or_else(|| MocktapError::InvalidSpec("missing 'openapi' version field".into()))?;

    let version = if version_str.starts_with("3.0") {
        OpenApiVersion::V30(version_str.to_string())
    } else if version_str.starts_with("3.1") {
        OpenApiVersion::V31(version_str.to_string())
    } else {
        return Err(MocktapError::InvalidSpec(format!(
            "unsupported OpenAPI version '{version_str}' (expected 3.0.x or 3.1.x)"
        )));
    };

    let info = obj.get("info").and_then(Value::as_object);
    let title = info
        .and_then(|i| i.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("Untitled API")
        .to_string();
    let api_version = info
        .and_then(|i| i.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("0.0.0")
        .to_string();

    let base_paths = extract_base_paths(obj);

    let mut operations = Vec::new();
    if let Some(paths) = obj.get("paths").and_then(Value::as_object) {
        let mut active_refs = HashSet::new();
        for (path_template, path_item_raw) in paths {
            let path_item = resolve_value(&root, path_item_raw, &mut active_refs, 0)?;
            let Some(path_obj) = path_item.as_object() else {
                continue;
            };

            let shared_params =
                parse_parameters(&root, path_obj.get("parameters"), &mut active_refs)?;

            for &method in HTTP_METHODS {
                let Some(op_raw) = path_obj.get(method) else {
                    continue;
                };
                let op_val = resolve_value(&root, op_raw, &mut active_refs, 0)?;
                let Some(op_obj) = op_val.as_object() else {
                    continue;
                };

                let mut params = shared_params.clone();
                let op_params =
                    parse_parameters(&root, op_obj.get("parameters"), &mut active_refs)?;
                for op_param in op_params {
                    if let Some(existing) = params
                        .iter_mut()
                        .find(|p| p.name == op_param.name && p.location == op_param.location)
                    {
                        *existing = op_param;
                    } else {
                        params.push(op_param);
                    }
                }

                let request_body = match op_obj.get("requestBody") {
                    Some(rb) => Some(parse_request_body(&root, rb, &mut active_refs)?),
                    None => None,
                };

                let responses = parse_responses(&root, op_obj.get("responses"), &mut active_refs)?;

                operations.push(Operation {
                    method: method.to_ascii_uppercase(),
                    path: path_template.clone(),
                    operation_id: op_obj
                        .get("operationId")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    summary: op_obj
                        .get("summary")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    parameters: params,
                    request_body,
                    responses,
                });
            }
        }
    }

    let router = CompiledRouter::compile(&operations);

    Ok(OpenApiSpec {
        version,
        title,
        api_version,
        base_paths,
        operations,
        router,
    })
}

fn parse_json_or_yaml(input: &str) -> Result<Value> {
    let trimmed = input.trim_start();
    if trimmed.starts_with('{') {
        serde_json::from_str::<Value>(input)
            .map_err(|e| MocktapError::ParseSpec(format!("JSON error: {e}")))
    } else {
        serde_yaml::from_str::<Value>(input)
            .map_err(|e| MocktapError::ParseSpec(format!("YAML error: {e}")))
    }
}

fn extract_base_paths(root: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(servers) = root.get("servers").and_then(Value::as_array) else {
        return out;
    };
    for server in servers {
        let Some(url) = server.get("url").and_then(Value::as_str) else {
            continue;
        };
        let path_part = if let Some(idx) = url.find("://") {
            let after_scheme = &url[idx + 3..];
            after_scheme
                .find('/')
                .map(|slash| &after_scheme[slash..])
                .unwrap_or("")
        } else if url.starts_with('/') {
            url
        } else {
            ""
        };
        let clean = path_part.trim_end_matches('/');
        if !clean.is_empty() && clean != "/" && !out.iter().any(|p| p == clean) {
            out.push(clean.to_string());
        }
    }
    out
}

/// Resolves local `#/...` `$ref` chains with cycle detection.
/// If a reference forms a cycle, returns a sentinel object `{"$mocktap_cyclic_ref": true}`.
fn resolve_value(
    root: &Value,
    value: &Value,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Result<Value> {
    if depth > MAX_REF_DEPTH {
        let mut sentinel = Map::new();
        sentinel.insert("$mocktap_cyclic_ref".into(), Value::Bool(true));
        return Ok(Value::Object(sentinel));
    }

    let Some(obj) = value.as_object() else {
        return Ok(value.clone());
    };

    let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) else {
        return Ok(value.clone());
    };

    if active_refs.contains(ref_str) {
        let mut sentinel = Map::new();
        sentinel.insert("$mocktap_cyclic_ref".into(), Value::Bool(true));
        return Ok(Value::Object(sentinel));
    }

    let target = lookup_local_ref(root, ref_str)?;
    active_refs.insert(ref_str.to_string());
    let resolved = resolve_value(root, target, active_refs, depth + 1);
    active_refs.remove(ref_str);
    let mut resolved = resolved?;

    // OpenAPI 3.1 allows sibling keywords alongside `$ref` (e.g. description, example, default)
    if obj.len() > 1
        && let Some(resolved_obj) = resolved.as_object_mut()
    {
        for (k, v) in obj {
            if k != "$ref" {
                resolved_obj.insert(k.clone(), v.clone());
            }
        }
    }
    Ok(resolved)
}

fn lookup_local_ref<'a>(root: &'a Value, reference: &str) -> Result<&'a Value> {
    if !reference.starts_with("#/") {
        return Err(MocktapError::RefResolution {
            reference: reference.to_string(),
            reason: "only local JSON Pointer references starting with '#/' are supported".into(),
        });
    }
    let pointer = &reference[2..];
    let mut current = root;
    for raw_token in pointer.split('/') {
        let token = raw_token.replace("~1", "/").replace("~0", "~");
        current = match current {
            Value::Object(map) => map.get(&token).ok_or_else(|| MocktapError::RefResolution {
                reference: reference.to_string(),
                reason: format!("segment '{token}' not found"),
            })?,
            Value::Array(arr) => {
                let idx = token
                    .parse::<usize>()
                    .map_err(|_| MocktapError::RefResolution {
                        reference: reference.to_string(),
                        reason: format!("invalid array index '{token}'"),
                    })?;
                arr.get(idx).ok_or_else(|| MocktapError::RefResolution {
                    reference: reference.to_string(),
                    reason: format!("array index {idx} out of bounds"),
                })?
            }
            _ => {
                return Err(MocktapError::RefResolution {
                    reference: reference.to_string(),
                    reason: format!("cannot traverse into non-container at '{token}'"),
                });
            }
        };
    }
    Ok(current)
}

fn parse_parameters(
    root: &Value,
    raw: Option<&Value>,
    active_refs: &mut HashSet<String>,
) -> Result<Vec<Parameter>> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut params = Vec::with_capacity(arr.len());
    for item in arr {
        let val = resolve_value(root, item, active_refs, 0)?;
        let Some(obj) = val.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        let location = match obj.get("in").and_then(Value::as_str) {
            Some("path") => ParamLocation::Path,
            Some("query") => ParamLocation::Query,
            Some("header") => ParamLocation::Header,
            Some("cookie") => ParamLocation::Cookie,
            _ => continue,
        };
        let required = if location == ParamLocation::Path {
            true
        } else {
            obj.get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let schema = match obj.get("schema") {
            Some(s) => Some(parse_schema(root, s, active_refs, 0)?),
            None => None,
        };
        let example = obj.get("example").cloned();
        params.push(Parameter {
            name: name.to_string(),
            location,
            required,
            schema,
            example,
        });
    }
    Ok(params)
}

fn parse_request_body(
    root: &Value,
    raw: &Value,
    active_refs: &mut HashSet<String>,
) -> Result<RequestBodySpec> {
    let val = resolve_value(root, raw, active_refs, 0)?;
    let obj = val
        .as_object()
        .ok_or_else(|| MocktapError::InvalidSpec("requestBody must be an object".into()))?;
    let required = obj
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let content = parse_content_map(root, obj.get("content"), active_refs)?;
    Ok(RequestBodySpec { required, content })
}

fn parse_responses(
    root: &Value,
    raw: Option<&Value>,
    active_refs: &mut HashSet<String>,
) -> Result<BTreeMap<String, ResponseSpec>> {
    let mut out = BTreeMap::new();
    let Some(map) = raw.and_then(Value::as_object) else {
        return Ok(out);
    };
    for (status, resp_raw) in map {
        let val = resolve_value(root, resp_raw, active_refs, 0)?;
        let Some(obj) = val.as_object() else {
            continue;
        };
        let description = obj
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let headers = parse_headers(root, obj.get("headers"), active_refs)?;
        let content = parse_content_map(root, obj.get("content"), active_refs)?;
        out.insert(
            status.clone(),
            ResponseSpec {
                description,
                headers,
                content,
            },
        );
    }
    Ok(out)
}

fn parse_headers(
    root: &Value,
    raw: Option<&Value>,
    active_refs: &mut HashSet<String>,
) -> Result<BTreeMap<String, HeaderSpec>> {
    let mut out = BTreeMap::new();
    let Some(map) = raw.and_then(Value::as_object) else {
        return Ok(out);
    };
    for (name, h_raw) in map {
        let val = resolve_value(root, h_raw, active_refs, 0)?;
        let Some(obj) = val.as_object() else {
            continue;
        };
        let required = obj
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let schema = match obj.get("schema") {
            Some(s) => Some(parse_schema(root, s, active_refs, 0)?),
            None => None,
        };
        let example = obj.get("example").cloned();
        out.insert(
            name.clone(),
            HeaderSpec {
                required,
                schema,
                example,
            },
        );
    }
    Ok(out)
}

fn parse_content_map(
    root: &Value,
    raw: Option<&Value>,
    active_refs: &mut HashSet<String>,
) -> Result<BTreeMap<String, MediaTypeSpec>> {
    let mut out = BTreeMap::new();
    let Some(map) = raw.and_then(Value::as_object) else {
        return Ok(out);
    };
    for (media_type, mt_raw) in map {
        let Some(obj) = mt_raw.as_object() else {
            continue;
        };
        let schema = match obj.get("schema") {
            Some(s) => Some(parse_schema(root, s, active_refs, 0)?),
            None => None,
        };
        let example = obj.get("example").cloned();
        let mut examples = BTreeMap::new();
        if let Some(ex_map) = obj.get("examples").and_then(Value::as_object) {
            for (ex_name, ex_raw) in ex_map {
                let ex_val = resolve_value(root, ex_raw, active_refs, 0)?;
                if let Some(inner) = ex_val.as_object().and_then(|o| o.get("value")) {
                    examples.insert(ex_name.clone(), inner.clone());
                } else {
                    examples.insert(ex_name.clone(), ex_val);
                }
            }
        }
        out.insert(
            media_type.clone(),
            MediaTypeSpec {
                schema,
                example,
                examples,
            },
        );
    }
    Ok(out)
}

pub(crate) fn parse_schema(
    root: &Value,
    raw: &Value,
    active_refs: &mut HashSet<String>,
    depth: usize,
) -> Result<Schema> {
    if depth > MAX_REF_DEPTH {
        return Ok(Schema {
            is_cyclic_ref: true,
            ..Schema::default()
        });
    }

    // Track ref string directly around recursive schema parsing to break recursive type cycles.
    let ref_str = raw
        .as_object()
        .and_then(|o| o.get("$ref"))
        .and_then(Value::as_str)
        .map(str::to_string);

    if let Some(ref r) = ref_str {
        if active_refs.contains(r) {
            return Ok(Schema {
                is_cyclic_ref: true,
                ..Schema::default()
            });
        }
        let target = lookup_local_ref(root, r)?;
        active_refs.insert(r.clone());
        let mut parsed = parse_schema(root, target, active_refs, depth + 1);
        active_refs.remove(r);

        // Apply OpenAPI 3.1 sibling overrides if present
        if let Ok(ref mut schema) = parsed
            && let Some(raw_obj) = raw.as_object()
            && raw_obj.len() > 1
        {
            if let Some(ex) = raw_obj.get("example") {
                schema.example = Some(ex.clone());
            }
            if let Some(def) = raw_obj.get("default") {
                schema.default = Some(def.clone());
            }
            if let Some(nullable) = raw_obj.get("nullable").and_then(Value::as_bool) {
                schema.nullable = nullable;
            }
        }
        return parsed;
    }

    // JSON Schema boolean schemas (OpenAPI 3.1): `true` allows anything, `false` denies
    if raw.is_boolean() {
        return Ok(Schema::default());
    }

    let Some(obj) = raw.as_object() else {
        return Ok(Schema::default());
    };

    if obj
        .get("$mocktap_cyclic_ref")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(Schema {
            is_cyclic_ref: true,
            ..Schema::default()
        });
    }

    let mut schema = Schema::default();

    // Handle OpenAPI 3.0 `type: "string"` and OpenAPI 3.1 `type: ["string", "null"]`
    match obj.get("type") {
        Some(Value::String(s)) => {
            if let Some(t) = parse_schema_type(s) {
                schema.types.push(t);
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str()
                    && let Some(t) = parse_schema_type(s)
                {
                    schema.types.push(t);
                }
            }
        }
        _ => {}
    }

    schema.nullable = obj
        .get("nullable")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || schema.types.contains(&SchemaType::Null);

    schema.format = obj
        .get("format")
        .and_then(Value::as_str)
        .map(str::to_string);
    schema.default = obj.get("default").cloned();
    schema.example = obj.get("example").cloned();
    if let Some(examples) = obj.get("examples").and_then(Value::as_array) {
        schema.examples = examples.clone();
    }
    schema.const_value = obj.get("const").cloned();
    if let Some(enums) = obj.get("enum").and_then(Value::as_array) {
        schema.enum_values = enums.clone();
    }

    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (k, prop_raw) in props {
            schema.properties.insert(
                k.clone(),
                parse_schema(root, prop_raw, active_refs, depth + 1)?,
            );
        }
    }

    if let Some(req) = obj.get("required").and_then(Value::as_array) {
        schema.required = req
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
    }

    schema.additional_properties = match obj.get("additionalProperties") {
        Some(Value::Bool(true)) => Some(AdditionalProperties::Allow),
        Some(Value::Bool(false)) => Some(AdditionalProperties::Deny),
        Some(other @ Value::Object(_)) => Some(AdditionalProperties::Schema(Box::new(
            parse_schema(root, other, active_refs, depth + 1)?,
        ))),
        _ => None,
    };

    if let Some(items_raw) = obj.get("items") {
        schema.items = Some(Box::new(parse_schema(
            root,
            items_raw,
            active_refs,
            depth + 1,
        )?));
    }

    schema.min_items = obj
        .get("minItems")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    schema.max_items = obj
        .get("maxItems")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    schema.unique_items = obj
        .get("uniqueItems")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    schema.min_length = obj
        .get("minLength")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    schema.max_length = obj
        .get("maxLength")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    schema.pattern = obj
        .get("pattern")
        .and_then(Value::as_str)
        .map(str::to_string);

    let min_val = obj.get("minimum").and_then(Value::as_f64);
    let max_val = obj.get("maximum").and_then(Value::as_f64);

    // Handle OpenAPI 3.0 boolean exclusiveMinimum/Maximum vs OpenAPI 3.1 numeric exclusiveMinimum/Maximum
    match obj.get("exclusiveMinimum") {
        Some(Value::Bool(true)) => {
            schema.exclusive_minimum = min_val;
        }
        Some(Value::Number(n)) => {
            schema.exclusive_minimum = n.as_f64();
            schema.minimum = min_val;
        }
        _ => {
            schema.minimum = min_val;
        }
    }

    match obj.get("exclusiveMaximum") {
        Some(Value::Bool(true)) => {
            schema.exclusive_maximum = max_val;
        }
        Some(Value::Number(n)) => {
            schema.exclusive_maximum = n.as_f64();
            schema.maximum = max_val;
        }
        _ => {
            schema.maximum = max_val;
        }
    }

    schema.multiple_of = obj.get("multipleOf").and_then(Value::as_f64);

    if let Some(arr) = obj.get("allOf").and_then(Value::as_array) {
        for item in arr {
            schema
                .all_of
                .push(parse_schema(root, item, active_refs, depth + 1)?);
        }
    }
    if let Some(arr) = obj.get("oneOf").and_then(Value::as_array) {
        for item in arr {
            schema
                .one_of
                .push(parse_schema(root, item, active_refs, depth + 1)?);
        }
    }
    if let Some(arr) = obj.get("anyOf").and_then(Value::as_array) {
        for item in arr {
            schema
                .any_of
                .push(parse_schema(root, item, active_refs, depth + 1)?);
        }
    }
    if let Some(not_raw) = obj.get("not") {
        schema.not = Some(Box::new(parse_schema(
            root,
            not_raw,
            active_refs,
            depth + 1,
        )?));
    }

    Ok(schema)
}

fn parse_schema_type(s: &str) -> Option<SchemaType> {
    match s {
        "object" => Some(SchemaType::Object),
        "array" => Some(SchemaType::Array),
        "string" => Some(SchemaType::String),
        "integer" => Some(SchemaType::Integer),
        "number" => Some(SchemaType::Number),
        "boolean" => Some(SchemaType::Boolean),
        "null" => Some(SchemaType::Null),
        _ => None,
    }
}
