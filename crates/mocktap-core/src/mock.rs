use std::collections::BTreeMap;

use serde_json::{Map, Number, Value};

use crate::openapi::{
    AdditionalProperties, MediaTypeSpec, OpenApiSpec, Operation, ResponseSpec, RouteMatch, Schema,
    SchemaType,
};
use crate::prng::DeterministicRng;

const MAX_GEN_DEPTH: usize = 8;

const FAKE_FIRST_NAMES: &[&str] = &[
    "alice", "bob", "charlie", "diana", "elena", "felix", "grace", "hugo", "iris", "jules", "kai",
    "luna", "milo", "nova", "oscar", "piper",
];
const FAKE_WORDS: &[&str] = &[
    "amber", "beacon", "cedar", "delta", "ember", "falcon", "granite", "harbor", "indigo",
    "jasper", "kestrel", "lantern", "meadow", "nebula", "orchid", "quartz", "river", "summit",
    "timber", "vector",
];
const FAKE_DOMAINS: &[&str] = &[
    "example.com",
    "acme.dev",
    "mocktap.io",
    "test.local",
    "demo.org",
];

#[derive(Debug, Clone)]
pub struct MockConfig {
    pub dynamic: bool,
    pub seed: u64,
}

impl Default for MockConfig {
    fn default() -> Self {
        Self {
            dynamic: false,
            seed: 42,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreferOptions {
    pub code: Option<u16>,
    pub example: Option<String>,
    pub dynamic: Option<bool>,
}

impl PreferOptions {
    /// Parses Prism-compatible `Prefer` header (`Prefer: code=404, example=error_case, dynamic=true`)
    /// and query overrides (`__code=404`, `__example=error_case`, `__dynamic=true`).
    pub fn from_request(
        headers: &BTreeMap<String, String>,
        query: &BTreeMap<String, String>,
    ) -> Self {
        let mut opts = Self::default();

        if let Some(prefer) = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("prefer"))
            .map(|(_, v)| v.as_str())
        {
            for part in prefer.split([',', ';']) {
                let part = part.trim();
                if let Some((k, v)) = part.split_once('=') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim().trim_matches('"');
                    match key.as_str() {
                        "code" => {
                            if let Ok(c) = val.parse::<u16>() {
                                opts.code = Some(c);
                            }
                        }
                        "example" => {
                            if !val.is_empty() {
                                opts.example = Some(val.to_string());
                            }
                        }
                        "dynamic" => {
                            if let Ok(b) = val.parse::<bool>() {
                                opts.dynamic = Some(b);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        // Query parameters override header values (matches Prism `__code` / `__example` / `__dynamic`)
        if let Some(code_str) = query.get("__code")
            && let Ok(c) = code_str.parse::<u16>()
        {
            opts.code = Some(c);
        }
        if let Some(ex) = query.get("__example")
            && !ex.is_empty()
        {
            opts.example = Some(ex.clone());
        }
        if let Some(dyn_str) = query.get("__dynamic")
            && let Ok(b) = dyn_str.parse::<bool>()
        {
            opts.dynamic = Some(b);
        }

        opts
    }
}

#[derive(Debug, Clone)]
pub struct GeneratedMockResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Value>,
}

/// Generates a Prism-compatible mock response for an incoming request.
pub fn generate_mock_for_request(
    spec: &OpenApiSpec,
    method: &str,
    path: &str,
    headers: &BTreeMap<String, String>,
    query: &BTreeMap<String, String>,
    config: &MockConfig,
    request_seq: u64,
) -> GeneratedMockResponse {
    match spec.match_route(method, path) {
        RouteMatch::Matched { operation, .. } => {
            let prefer = PreferOptions::from_request(headers, query);
            let accept = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("accept"))
                .map(|(_, v)| v.as_str());
            generate_mock_for_operation(operation, &prefer, accept, config, request_seq)
        }
        RouteMatch::MethodNotAllowed { allowed } => {
            let mut resp_headers = BTreeMap::new();
            resp_headers.insert("Allow".into(), allowed.join(", "));
            GeneratedMockResponse {
                status: 405,
                content_type: Some("application/json".into()),
                headers: resp_headers,
                body: Some(serde_json::json!({
                    "error": "Method Not Allowed",
                    "method": method,
                    "path": path,
                    "allowed": allowed
                })),
            }
        }
        RouteMatch::NotFound => GeneratedMockResponse {
            status: 404,
            content_type: Some("application/json".into()),
            headers: BTreeMap::new(),
            body: Some(serde_json::json!({
                "error": "Route not found in OpenAPI specification",
                "method": method,
                "path": path
            })),
        },
    }
}

pub fn generate_mock_for_operation(
    operation: &Operation,
    prefer: &PreferOptions,
    accept: Option<&str>,
    config: &MockConfig,
    request_seq: u64,
) -> GeneratedMockResponse {
    let dynamic = prefer.dynamic.unwrap_or(config.dynamic);
    let mut rng = DeterministicRng::new(
        config
            .seed
            .wrapping_add(request_seq.wrapping_mul(0x9e37_79b9)),
    );

    let (status, response_spec) = select_response(operation, prefer.code);

    let Some(response_spec) = response_spec else {
        return GeneratedMockResponse {
            status,
            content_type: None,
            headers: BTreeMap::new(),
            body: None,
        };
    };

    let mut headers = BTreeMap::new();
    for (name, h_spec) in &response_spec.headers {
        let val = if let Some(ex) = &h_spec.example {
            value_to_header_string(ex)
        } else if let Some(schema) = &h_spec.schema {
            let v = generate_value_from_schema(schema, dynamic, &mut rng, 0);
            value_to_header_string(&v)
        } else {
            "mock".to_string()
        };
        headers.insert(name.clone(), val);
    }

    if status == 204 || response_spec.content.is_empty() {
        return GeneratedMockResponse {
            status,
            content_type: None,
            headers,
            body: None,
        };
    }

    let Some((content_type, media_spec)) = select_media_type(&response_spec.content, accept) else {
        return GeneratedMockResponse {
            status,
            content_type: None,
            headers,
            body: None,
        };
    };

    let body = generate_media_body(media_spec, prefer.example.as_deref(), dynamic, &mut rng);

    GeneratedMockResponse {
        status,
        content_type: Some(content_type.to_string()),
        headers,
        body: Some(body),
    }
}

fn select_response(
    operation: &Operation,
    preferred_code: Option<u16>,
) -> (u16, Option<&ResponseSpec>) {
    if let Some(code) = preferred_code {
        if let Some((_, spec)) = operation.find_response(code) {
            return (code, Some(spec));
        }
        return (code, None);
    }

    // Prefer lowest 2xx status code (200, 201, 202, 204, ...)
    let mut numeric_codes: Vec<(u16, &ResponseSpec)> = operation
        .responses
        .iter()
        .filter_map(|(k, v)| k.parse::<u16>().ok().map(|code| (code, v)))
        .collect();
    numeric_codes.sort_by_key(|(c, _)| *c);

    if let Some((code, spec)) = numeric_codes.iter().find(|(c, _)| (200..300).contains(c)) {
        return (*code, Some(*spec));
    }

    if let Some(spec) = operation
        .responses
        .get("2XX")
        .or_else(|| operation.responses.get("2xx"))
    {
        return (200, Some(spec));
    }

    if let Some(spec) = operation.responses.get("default") {
        return (200, Some(spec));
    }

    if let Some((code, spec)) = numeric_codes.first() {
        return (*code, Some(*spec));
    }

    (200, None)
}

fn select_media_type<'a>(
    content: &'a BTreeMap<String, MediaTypeSpec>,
    accept: Option<&str>,
) -> Option<(&'a str, &'a MediaTypeSpec)> {
    if let Some(accept_hdr) = accept {
        for raw_range in accept_hdr.split(',') {
            let range = raw_range.split(';').next().unwrap_or("").trim();
            if range.is_empty() || range == "*/*" {
                break;
            }
            if let Some((k, v)) = content.iter().find(|(mt, _)| media_type_matches(mt, range)) {
                return Some((k.as_str(), v));
            }
        }
    }

    if let Some((k, v)) = content.get_key_value("application/json") {
        return Some((k.as_str(), v));
    }
    if let Some((k, v)) = content
        .iter()
        .find(|(mt, _)| mt.ends_with("+json") || mt.contains("json"))
    {
        return Some((k.as_str(), v));
    }
    content.iter().next().map(|(k, v)| (k.as_str(), v))
}

fn media_type_matches(candidate: &str, range: &str) -> bool {
    let cand = candidate.split(';').next().unwrap_or("").trim();
    if range == "*/*" || cand.eq_ignore_ascii_case(range) {
        return true;
    }
    if let Some((r_type, r_sub)) = range.split_once('/')
        && let Some((c_type, _)) = cand.split_once('/')
        && r_sub == "*"
    {
        return r_type.eq_ignore_ascii_case(c_type);
    }
    false
}

fn generate_media_body(
    media: &MediaTypeSpec,
    preferred_example: Option<&str>,
    dynamic: bool,
    rng: &mut DeterministicRng,
) -> Value {
    // Explicit Prefer: example=<name> always wins if found
    if let Some(name) = preferred_example
        && let Some(val) = media.examples.get(name)
    {
        return val.clone();
    }

    if !dynamic {
        if let Some(ex) = &media.example {
            return ex.clone();
        }
        if let Some(val) = media.examples.values().next() {
            return val.clone();
        }
    }

    if let Some(schema) = &media.schema {
        return generate_value_from_schema(schema, dynamic, rng, 0);
    }

    if let Some(ex) = &media.example {
        return ex.clone();
    }
    if let Some(val) = media.examples.values().next() {
        return val.clone();
    }

    Value::Object(Map::new())
}

pub fn generate_value_from_schema(
    schema: &Schema,
    dynamic: bool,
    rng: &mut DeterministicRng,
    depth: usize,
) -> Value {
    if schema.is_cyclic_ref || depth >= MAX_GEN_DEPTH {
        return if schema.allows_null() {
            Value::Null
        } else {
            match schema.inferred_type() {
                Some(SchemaType::Array) => Value::Array(Vec::new()),
                Some(SchemaType::Object) => Value::Object(Map::new()),
                Some(SchemaType::String) => Value::String("string".into()),
                Some(SchemaType::Integer) => Value::Number(0.into()),
                Some(SchemaType::Number) => Value::Number(Number::from_f64(0.0).unwrap()),
                Some(SchemaType::Boolean) => Value::Bool(false),
                _ => Value::Null,
            }
        };
    }

    if let Some(c) = &schema.const_value {
        return c.clone();
    }

    if !schema.enum_values.is_empty() {
        return if dynamic {
            rng.pick(&schema.enum_values).clone()
        } else {
            schema.enum_values[0].clone()
        };
    }

    if !dynamic {
        if let Some(ex) = &schema.example {
            return ex.clone();
        }
        if let Some(first_ex) = schema.examples.first() {
            return first_ex.clone();
        }
        if let Some(def) = &schema.default {
            return def.clone();
        }
    }

    // Composition keywords
    if !schema.all_of.is_empty() {
        let merged = merge_all_of_schema(schema);
        return generate_value_from_schema(&merged, dynamic, rng, depth + 1);
    }
    if !schema.one_of.is_empty() {
        let chosen = if dynamic {
            rng.pick(&schema.one_of)
        } else {
            &schema.one_of[0]
        };
        return generate_value_from_schema(chosen, dynamic, rng, depth + 1);
    }
    if !schema.any_of.is_empty() {
        let chosen = if dynamic {
            rng.pick(&schema.any_of)
        } else {
            &schema.any_of[0]
        };
        return generate_value_from_schema(chosen, dynamic, rng, depth + 1);
    }

    match schema.inferred_type() {
        Some(SchemaType::Object) => generate_object(schema, dynamic, rng, depth),
        Some(SchemaType::Array) => generate_array(schema, dynamic, rng, depth),
        Some(SchemaType::String) => Value::String(generate_string(schema, dynamic, rng)),
        Some(SchemaType::Integer) => generate_integer(schema, dynamic, rng),
        Some(SchemaType::Number) => generate_number(schema, dynamic, rng),
        Some(SchemaType::Boolean) => Value::Bool(if dynamic { rng.next_bool() } else { true }),
        Some(SchemaType::Null) => Value::Null,
        None => {
            if let Some(def) = &schema.default {
                def.clone()
            } else {
                Value::Object(Map::new())
            }
        }
    }
}

fn merge_all_of_schema(schema: &Schema) -> Schema {
    let mut merged = schema.clone();
    merged.all_of.clear();
    for sub in &schema.all_of {
        let sub_resolved = if !sub.all_of.is_empty() {
            merge_all_of_schema(sub)
        } else {
            sub.clone()
        };
        if merged.types.is_empty() {
            merged.types = sub_resolved.types;
        }
        if merged.format.is_none() {
            merged.format = sub_resolved.format;
        }
        for (k, v) in sub_resolved.properties {
            merged.properties.insert(k, v);
        }
        for req in sub_resolved.required {
            if !merged.required.contains(&req) {
                merged.required.push(req);
            }
        }
        if merged.items.is_none() {
            merged.items = sub_resolved.items;
        }
        if merged.additional_properties.is_none() {
            merged.additional_properties = sub_resolved.additional_properties;
        }
        if merged.minimum.is_none() {
            merged.minimum = sub_resolved.minimum;
        }
        if merged.maximum.is_none() {
            merged.maximum = sub_resolved.maximum;
        }
        if merged.min_length.is_none() {
            merged.min_length = sub_resolved.min_length;
        }
        if merged.max_length.is_none() {
            merged.max_length = sub_resolved.max_length;
        }
    }
    merged
}

fn generate_object(
    schema: &Schema,
    dynamic: bool,
    rng: &mut DeterministicRng,
    depth: usize,
) -> Value {
    let mut map = Map::new();
    for (prop_name, prop_schema) in &schema.properties {
        let val = generate_value_from_schema(prop_schema, dynamic, rng, depth + 1);
        map.insert(prop_name.clone(), val);
    }
    if map.is_empty()
        && let Some(AdditionalProperties::Schema(ap_schema)) = &schema.additional_properties
    {
        let val = generate_value_from_schema(ap_schema, dynamic, rng, depth + 1);
        map.insert("additionalProp1".into(), val);
    }
    Value::Object(map)
}

fn generate_array(
    schema: &Schema,
    dynamic: bool,
    rng: &mut DeterministicRng,
    depth: usize,
) -> Value {
    let min = schema.min_items.unwrap_or(1);
    let max = schema
        .max_items
        .unwrap_or_else(|| min.max(if dynamic { 3 } else { 1 }));
    let count = if dynamic {
        rng.range_usize(min, max.min(min + 5))
    } else {
        min.max(1).min(max)
    };
    let mut items = Vec::with_capacity(count);
    if let Some(item_schema) = &schema.items {
        for _ in 0..count {
            items.push(generate_value_from_schema(
                item_schema,
                dynamic,
                rng,
                depth + 1,
            ));
        }
    }
    Value::Array(items)
}

fn generate_string(schema: &Schema, dynamic: bool, rng: &mut DeterministicRng) -> String {
    if let Some(fmt) = schema.format.as_deref() {
        let formatted = match fmt {
            "uuid" => {
                if dynamic {
                    rng.next_uuid_v4()
                } else {
                    "550e8400-e29b-41d4-a716-446655440000".to_string()
                }
            }
            "email" => {
                if dynamic {
                    let user = rng.pick(FAKE_FIRST_NAMES);
                    let num = rng.range_usize(1, 999);
                    let domain = rng.pick(FAKE_DOMAINS);
                    format!("{user}{num}@{domain}")
                } else {
                    "user@example.com".to_string()
                }
            }
            "date-time" => {
                if dynamic {
                    let year = rng.range_usize(2023, 2026);
                    let month = rng.range_usize(1, 12);
                    let day = rng.range_usize(1, 28);
                    let hour = rng.range_usize(0, 23);
                    let min = rng.range_usize(0, 59);
                    let sec = rng.range_usize(0, 59);
                    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
                } else {
                    "2026-01-01T00:00:00Z".to_string()
                }
            }
            "date" => {
                if dynamic {
                    let year = rng.range_usize(2023, 2026);
                    let month = rng.range_usize(1, 12);
                    let day = rng.range_usize(1, 28);
                    format!("{year:04}-{month:02}-{day:02}")
                } else {
                    "2026-01-01".to_string()
                }
            }
            "ipv4" => {
                if dynamic {
                    format!(
                        "{}.{}.{}.{}",
                        rng.range_usize(10, 223),
                        rng.range_usize(0, 255),
                        rng.range_usize(0, 255),
                        rng.range_usize(1, 254)
                    )
                } else {
                    "192.0.2.1".to_string()
                }
            }
            "uri" | "url" => {
                if dynamic {
                    let domain = rng.pick(FAKE_DOMAINS);
                    let slug = rng.pick(FAKE_WORDS);
                    format!("https://{domain}/{slug}")
                } else {
                    "https://example.com/resource".to_string()
                }
            }
            "hostname" => {
                if dynamic {
                    format!("{}.{}", rng.pick(FAKE_WORDS), rng.pick(FAKE_DOMAINS))
                } else {
                    "api.example.com".to_string()
                }
            }
            _ => String::new(),
        };
        if !formatted.is_empty() {
            return enforce_string_bounds(formatted, schema.min_length, schema.max_length);
        }
    }

    let base = if dynamic {
        let w1 = rng.pick(FAKE_WORDS);
        let w2 = rng.pick(FAKE_WORDS);
        format!("{w1}-{w2}")
    } else {
        "string".to_string()
    };

    enforce_string_bounds(base, schema.min_length, schema.max_length)
}

fn enforce_string_bounds(mut s: String, min_len: Option<usize>, max_len: Option<usize>) -> String {
    if let Some(min) = min_len {
        while s.chars().count() < min {
            s.push('a');
        }
    }
    if let Some(max) = max_len
        && s.chars().count() > max
    {
        s = s.chars().take(max).collect();
    }
    s
}

fn generate_integer(schema: &Schema, dynamic: bool, rng: &mut DeterministicRng) -> Value {
    let min = match (schema.minimum, schema.exclusive_minimum) {
        (_, Some(ex)) => (ex.floor() as i64).saturating_add(1),
        (Some(m), None) => m.ceil() as i64,
        (None, None) => 0,
    };
    let max = match (schema.maximum, schema.exclusive_maximum) {
        (_, Some(ex)) => (ex.ceil() as i64).saturating_sub(1),
        (Some(m), None) => m.floor() as i64,
        (None, None) => min.saturating_add(100),
    };
    let clamped_max = max.max(min);
    let mut value = if dynamic {
        rng.range_i64(min, clamped_max)
    } else {
        min
    };
    if let Some(mult) = schema.multiple_of
        && mult >= 1.0
    {
        let step = mult as i64;
        if step > 0 {
            let rem = value.rem_euclid(step);
            if rem != 0 {
                let candidate = value.saturating_add(step - rem);
                if candidate <= clamped_max {
                    value = candidate;
                } else {
                    value = value.saturating_sub(rem);
                }
            }
        }
    }
    Value::Number(value.into())
}

fn generate_number(schema: &Schema, dynamic: bool, rng: &mut DeterministicRng) -> Value {
    let min = match (schema.minimum, schema.exclusive_minimum) {
        (_, Some(ex)) => ex + 0.01,
        (Some(m), None) => m,
        (None, None) => 0.0,
    };
    let max = match (schema.maximum, schema.exclusive_maximum) {
        (_, Some(ex)) => ex - 0.01,
        (Some(m), None) => m,
        (None, None) => min + 100.0,
    };
    let clamped_max = if max < min { min } else { max };
    let val = if dynamic {
        let raw = min + rng.next_f64() * (clamped_max - min);
        (raw * 100.0).round() / 100.0
    } else {
        (min * 100.0).round() / 100.0
    };
    let safe = val.clamp(min, clamped_max);
    Value::Number(Number::from_f64(safe).unwrap_or_else(|| 0.into()))
}

fn value_to_header_string(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => val.to_string(),
    }
}
