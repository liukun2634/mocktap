use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::openapi::{
    AdditionalProperties, OpenApiSpec, Operation, ParamLocation, RouteMatch, Schema, SchemaType,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViolationDirection {
    Request,
    Response,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    pub direction: ViolationDirection,
    pub severity: Severity,
    pub location: String,
    pub pointer: String,
    pub code: String,
    pub expected: String,
    pub actual: String,
    pub message: String,
}

impl Violation {
    fn error(
        direction: ViolationDirection,
        location: impl Into<String>,
        pointer: impl Into<String>,
        code: impl Into<String>,
        expected: impl Into<String>,
        actual: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            direction,
            severity: Severity::Error,
            location: location.into(),
            pointer: pointer.into(),
            code: code.into(),
            expected: expected.into(),
            actual: actual.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ValidationResult {
    pub violations: Vec<Violation>,
}

impl ValidationResult {
    pub fn is_valid(&self) -> bool {
        !self.has_errors()
    }

    pub fn has_errors(&self) -> bool {
        self.violations
            .iter()
            .any(|v| v.severity == Severity::Error)
    }

    pub fn extend(&mut self, other: ValidationResult) {
        self.violations.extend(other.violations);
    }
}

#[derive(Debug, Clone)]
pub struct HttpRequestData {
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Value>,
    pub raw_body_present: bool,
}

#[derive(Debug, Clone)]
pub struct HttpResponseData {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Value>,
    pub raw_body_present: bool,
}

/// Serializable JSONL traffic record used by `--record` and `mocktap check`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrafficRecord {
    pub timestamp: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    #[serde(default)]
    pub request_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub request_body: Option<Value>,
    pub status: u16,
    #[serde(default)]
    pub response_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub response_body: Option<Value>,
    #[serde(default)]
    pub latency_ms: f64,
    #[serde(default)]
    pub violations: Vec<Violation>,
}

fn default_error_severity() -> Severity {
    Severity::Error
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointViolationGroup {
    pub method: String,
    pub path: String,
    pub direction: ViolationDirection,
    #[serde(default = "default_error_severity")]
    pub severity: Severity,
    pub pointer: String,
    pub code: String,
    pub count: usize,
    pub sample_message: String,
    pub expected: String,
    pub actual: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractReport {
    pub spec_title: String,
    pub spec_version: String,
    pub total_requests: usize,
    pub requests_with_violations: usize,
    pub total_violations: usize,
    pub error_violations: usize,
    pub warning_violations: usize,
    pub groups: Vec<EndpointViolationGroup>,
}

impl ContractReport {
    pub fn from_records(spec: &OpenApiSpec, records: &[TrafficRecord]) -> Self {
        let mut requests_with_violations = 0usize;
        let mut total_violations = 0usize;
        let mut error_violations = 0usize;
        let mut warning_violations = 0usize;
        let mut grouped: BTreeMap<
            (String, String, String, String, String),
            EndpointViolationGroup,
        > = BTreeMap::new();

        for rec in records {
            if !rec.violations.is_empty() {
                requests_with_violations += 1;
            }
            for v in &rec.violations {
                total_violations += 1;
                match v.severity {
                    Severity::Error => error_violations += 1,
                    Severity::Warning => warning_violations += 1,
                }
                let dir_str = match v.direction {
                    ViolationDirection::Request => "request",
                    ViolationDirection::Response => "response",
                };
                let key = (
                    rec.method.clone(),
                    rec.path.clone(),
                    dir_str.to_string(),
                    v.pointer.clone(),
                    v.code.clone(),
                );
                grouped
                    .entry(key)
                    .and_modify(|g| g.count += 1)
                    .or_insert_with(|| EndpointViolationGroup {
                        method: rec.method.clone(),
                        path: rec.path.clone(),
                        direction: v.direction,
                        severity: v.severity,
                        pointer: v.pointer.clone(),
                        code: v.code.clone(),
                        count: 1,
                        sample_message: v.message.clone(),
                        expected: v.expected.clone(),
                        actual: v.actual.clone(),
                    });
            }
        }

        let mut groups: Vec<EndpointViolationGroup> = grouped.into_values().collect();
        groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.path.cmp(&b.path)));

        Self {
            spec_title: spec.title.clone(),
            spec_version: spec.api_version.clone(),
            total_requests: records.len(),
            requests_with_violations,
            total_violations,
            error_violations,
            warning_violations,
            groups,
        }
    }

    pub fn to_markdown(&self) -> String {
        let mut md = String::new();
        md.push_str(&format!(
            "# OpenAPI Contract Report — {} ({})\n\n",
            self.spec_title, self.spec_version
        ));
        md.push_str(&format!(
            "- **Total requests checked**: {}\n- **Requests with violations**: {}\n- **Total violations**: {} ({} errors, {} warnings)\n\n",
            self.total_requests,
            self.requests_with_violations,
            self.total_violations,
            self.error_violations,
            self.warning_violations
        ));
        if self.groups.is_empty() {
            md.push_str("All requests and responses conformed to the OpenAPI specification.\n");
        } else {
            md.push_str("| Count | Direction | Method | Path | Pointer | Code | Message |\n");
            md.push_str("|---:|---|---|---|---|---|---|\n");
            for g in &self.groups {
                let dir = match g.direction {
                    ViolationDirection::Request => "request",
                    ViolationDirection::Response => "response",
                };
                let ptr = if g.pointer.is_empty() {
                    "-"
                } else {
                    &g.pointer
                };
                let msg = g.sample_message.replace('|', "\\|");
                md.push_str(&format!(
                    "| {} | {} | `{}` | `{}` | `{}` | `{}` | {} |\n",
                    g.count, dir, g.method, g.path, ptr, g.code, msg
                ));
            }
        }
        md
    }

    pub fn to_table(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "mocktap check — {} ({})\n",
            self.spec_title, self.spec_version
        ));
        out.push_str(&format!(
            "  checked {} exchange(s): {} with violations, {} total ({} error, {} warning)\n",
            self.total_requests,
            self.requests_with_violations,
            self.total_violations,
            self.error_violations,
            self.warning_violations
        ));
        for g in &self.groups {
            let ptr = if g.pointer.is_empty() {
                "/"
            } else {
                &g.pointer
            };
            out.push_str(&format!(
                "  [{:>3}x] {:?} {} {} ({}) [{}] {}\n",
                g.count, g.direction, g.method, g.path, ptr, g.code, g.sample_message
            ));
        }
        out
    }

    pub fn to_junit_xml(&self) -> String {
        let failures = self.groups.len();
        let tests = failures.max(1);
        let mut xml = String::new();
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        xml.push_str(&format!(
            "<testsuites tests=\"{tests}\" failures=\"{failures}\">\n"
        ));
        xml.push_str(&format!(
            "  <testsuite name=\"mocktap: {} ({})\" tests=\"{tests}\" failures=\"{failures}\">\n",
            escape_xml(&self.spec_title),
            escape_xml(&self.spec_version)
        ));
        if self.groups.is_empty() {
            xml.push_str(
                "    <testcase classname=\"mocktap.contract\" name=\"all-exchanges-conform\"/>\n",
            );
        } else {
            for g in &self.groups {
                let ptr = if g.pointer.is_empty() {
                    "/"
                } else {
                    &g.pointer
                };
                let dir = match g.direction {
                    ViolationDirection::Request => "request",
                    ViolationDirection::Response => "response",
                };
                let name = format!("{dir} {} {} {ptr} ({})", g.method, g.path, g.code);
                xml.push_str(&format!(
                    "    <testcase classname=\"mocktap.contract.{dir}\" name=\"{}\">\n      <failure type=\"{}\" message=\"{}\">Occurrences: {} | Expected: {} | Actual: {}</failure>\n    </testcase>\n",
                    escape_xml(&name),
                    escape_xml(&g.code),
                    escape_xml(&g.sample_message),
                    g.count,
                    escape_xml(&g.expected),
                    escape_xml(&g.actual),
                ));
            }
        }
        xml.push_str("  </testsuite>\n</testsuites>\n");
        xml
    }

    pub fn to_github_annotations(&self) -> String {
        let mut out = String::new();
        for g in &self.groups {
            let level = match g.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            let dir = match g.direction {
                ViolationDirection::Request => "request",
                ViolationDirection::Response => "response",
            };
            let ptr = if g.pointer.is_empty() {
                "/"
            } else {
                &g.pointer
            };
            out.push_str(&format!(
                "::{level} title=OpenAPI {dir} violation ({}) {} {}::{} {} {} [{}x] {} (expected: {}, actual: {})\n",
                g.code, g.method, g.path, g.method, g.path, ptr, g.count, g.sample_message, g.expected, g.actual
            ));
        }
        out
    }
}

pub(crate) fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Validates an incoming HTTP request against the OpenAPI specification.
pub fn validate_request(spec: &OpenApiSpec, req: &HttpRequestData) -> ValidationResult {
    let mut result = ValidationResult::default();
    match spec.match_route(&req.method, &req.path) {
        RouteMatch::NotFound => {
            result.violations.push(Violation::error(
                ViolationDirection::Request,
                "path",
                "",
                "UNDOCUMENTED_PATH",
                "documented OpenAPI path",
                format!("{} {}", req.method, req.path),
                format!("Path '{}' is not documented in the OpenAPI spec", req.path),
            ));
        }
        RouteMatch::MethodNotAllowed { allowed } => {
            result.violations.push(Violation::error(
                ViolationDirection::Request,
                "path",
                "",
                "METHOD_NOT_ALLOWED",
                allowed.join(", "),
                req.method.clone(),
                format!(
                    "Method '{}' is not allowed for path '{}' (expected one of: {})",
                    req.method,
                    req.path,
                    allowed.join(", ")
                ),
            ));
        }
        RouteMatch::Matched {
            operation,
            path_params,
        } => {
            validate_operation_request(operation, &path_params, req, &mut result);
        }
    }
    result
}

/// Validates an HTTP response against the OpenAPI specification for the matching request.
pub fn validate_response(
    spec: &OpenApiSpec,
    req: &HttpRequestData,
    resp: &HttpResponseData,
) -> ValidationResult {
    let mut result = ValidationResult::default();
    let RouteMatch::Matched { operation, .. } = spec.match_route(&req.method, &req.path) else {
        return result;
    };

    let Some((_, resp_spec)) = operation.find_response(resp.status) else {
        let documented: Vec<String> = operation.responses.keys().cloned().collect();
        result.violations.push(Violation::error(
            ViolationDirection::Response,
            "status",
            "",
            "UNDOCUMENTED_STATUS",
            if documented.is_empty() {
                "documented status".to_string()
            } else {
                documented.join(", ")
            },
            resp.status.to_string(),
            format!(
                "Response status {} is not documented for {} {}",
                resp.status, operation.method, operation.path
            ),
        ));
        return result;
    };

    if resp_spec.content.is_empty() {
        return result;
    }

    let content_type = find_header(&resp.headers, "content-type");
    let normalized_ct = content_type.map(|ct| {
        ct.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    });

    let matched_media = match normalized_ct.as_deref() {
        Some(ct) => find_matching_media_type(&resp_spec.content, ct),
        None => {
            if resp.raw_body_present || resp.body.is_some() {
                let expected: Vec<String> = resp_spec.content.keys().cloned().collect();
                result.violations.push(Violation::error(
                    ViolationDirection::Response,
                    "content-type",
                    "",
                    "MISSING_CONTENT_TYPE",
                    expected.join(", "),
                    "(missing)",
                    "Response is missing Content-Type header",
                ));
            }
            None
        }
    };

    if let (Some(ct), None) = (normalized_ct.as_deref(), matched_media) {
        let expected: Vec<String> = resp_spec.content.keys().cloned().collect();
        result.violations.push(Violation::error(
            ViolationDirection::Response,
            "content-type",
            "",
            "INVALID_CONTENT_TYPE",
            expected.join(", "),
            ct,
            format!(
                "Response Content-Type '{}' is not documented (expected: {})",
                ct,
                expected.join(", ")
            ),
        ));
        return result;
    }

    if let Some((ct_key, media_spec)) = matched_media
        && let Some(schema) = &media_spec.schema
        && is_json_media_type(ct_key)
    {
        match &resp.body {
            Some(json_val) => {
                validate_schema(
                    schema,
                    json_val,
                    "",
                    ViolationDirection::Response,
                    "body",
                    &mut result.violations,
                );
            }
            None if resp.raw_body_present => {
                result.violations.push(Violation::error(
                    ViolationDirection::Response,
                    "body",
                    "",
                    "INVALID_JSON",
                    "valid JSON body",
                    "malformed JSON",
                    "Response body is not valid JSON",
                ));
            }
            None => {}
        }
    }

    result
}

/// Validates a recorded HTTP exchange (both request and response).
pub fn validate_exchange(spec: &OpenApiSpec, record: &TrafficRecord) -> ValidationResult {
    let req = HttpRequestData {
        method: record.method.clone(),
        path: record.path.clone(),
        query: record.query.clone(),
        headers: record.request_headers.clone(),
        body: record.request_body.clone(),
        raw_body_present: record.request_body.is_some(),
    };
    let resp = HttpResponseData {
        status: record.status,
        headers: record.response_headers.clone(),
        body: record.response_body.clone(),
        raw_body_present: record.response_body.is_some(),
    };
    let mut res = validate_request(spec, &req);
    res.extend(validate_response(spec, &req, &resp));
    res
}

fn validate_operation_request(
    operation: &Operation,
    path_params: &BTreeMap<String, String>,
    req: &HttpRequestData,
    result: &mut ValidationResult,
) {
    // 1. Validate path, query, and header parameters
    for param in &operation.parameters {
        let raw_val = match param.location {
            ParamLocation::Path => path_params.get(&param.name).map(String::as_str),
            ParamLocation::Query => req.query.get(&param.name).map(String::as_str),
            ParamLocation::Header => find_header(&req.headers, &param.name),
            ParamLocation::Cookie => continue,
        };

        match raw_val {
            None => {
                if param.required {
                    result.violations.push(Violation::error(
                        ViolationDirection::Request,
                        param.location.as_str(),
                        format!("/{}", escape_json_pointer(&param.name)),
                        "MISSING_REQUIRED_PARAM",
                        format!(
                            "required {} parameter '{}'",
                            param.location.as_str(),
                            param.name
                        ),
                        "(missing)",
                        format!(
                            "Missing required {} parameter '{}'",
                            param.location.as_str(),
                            param.name
                        ),
                    ));
                }
            }
            Some(str_val) => {
                if let Some(schema) = &param.schema {
                    validate_stringified_param(
                        schema,
                        str_val,
                        param.location.as_str(),
                        &param.name,
                        &mut result.violations,
                    );
                }
            }
        }
    }

    // 2. Validate requestBody
    if let Some(rb) = &operation.request_body {
        if !req.raw_body_present && req.body.is_none() {
            if rb.required {
                result.violations.push(Violation::error(
                    ViolationDirection::Request,
                    "body",
                    "",
                    "MISSING_REQUEST_BODY",
                    "required request body",
                    "(empty)",
                    "Request body is required by OpenAPI spec",
                ));
            }
            return;
        }

        let content_type = find_header(&req.headers, "content-type").map(|ct| {
            ct.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        });

        let matched_media = match content_type.as_deref() {
            Some(ct) => find_matching_media_type(&rb.content, ct),
            None => {
                let expected: Vec<String> = rb.content.keys().cloned().collect();
                result.violations.push(Violation::error(
                    ViolationDirection::Request,
                    "content-type",
                    "",
                    "MISSING_CONTENT_TYPE",
                    expected.join(", "),
                    "(missing)",
                    "Request is missing Content-Type header",
                ));
                None
            }
        };

        if let (Some(ct), None) = (content_type.as_deref(), matched_media) {
            let expected: Vec<String> = rb.content.keys().cloned().collect();
            result.violations.push(Violation::error(
                ViolationDirection::Request,
                "content-type",
                "",
                "INVALID_CONTENT_TYPE",
                expected.join(", "),
                ct,
                format!(
                    "Request Content-Type '{}' is not accepted (expected: {})",
                    ct,
                    expected.join(", ")
                ),
            ));
            return;
        }

        if let Some((ct_key, media_spec)) = matched_media
            && let Some(schema) = &media_spec.schema
            && is_json_media_type(ct_key)
        {
            match &req.body {
                Some(json_val) => {
                    validate_schema(
                        schema,
                        json_val,
                        "",
                        ViolationDirection::Request,
                        "body",
                        &mut result.violations,
                    );
                }
                None => {
                    result.violations.push(Violation::error(
                        ViolationDirection::Request,
                        "body",
                        "",
                        "INVALID_JSON",
                        "valid JSON body",
                        "malformed JSON",
                        "Request body is not valid JSON",
                    ));
                }
            }
        }
    }
}

fn validate_stringified_param(
    schema: &Schema,
    raw: &str,
    location: &str,
    name: &str,
    violations: &mut Vec<Violation>,
) {
    let pointer = format!("/{}", escape_json_pointer(name));
    let coerced = match schema.primary_type() {
        Some(SchemaType::Integer) => match raw.parse::<i64>() {
            Ok(n) => Value::Number(n.into()),
            Err(_) => {
                violations.push(Violation::error(
                    ViolationDirection::Request,
                    location,
                    pointer,
                    "INVALID_PARAM_TYPE",
                    "integer",
                    raw,
                    format!(
                        "{} parameter '{}' expected integer, got '{}'",
                        location, name, raw
                    ),
                ));
                return;
            }
        },
        Some(SchemaType::Number) => match raw.parse::<f64>() {
            Ok(n) if n.is_finite() => {
                Value::Number(serde_json::Number::from_f64(n).unwrap_or_else(|| 0.into()))
            }
            _ => {
                violations.push(Violation::error(
                    ViolationDirection::Request,
                    location,
                    pointer,
                    "INVALID_PARAM_TYPE",
                    "number",
                    raw,
                    format!(
                        "{} parameter '{}' expected number, got '{}'",
                        location, name, raw
                    ),
                ));
                return;
            }
        },
        Some(SchemaType::Boolean) => match raw {
            "true" | "1" => Value::Bool(true),
            "false" | "0" => Value::Bool(false),
            _ => {
                violations.push(Violation::error(
                    ViolationDirection::Request,
                    location,
                    pointer,
                    "INVALID_PARAM_TYPE",
                    "boolean",
                    raw,
                    format!(
                        "{} parameter '{}' expected boolean, got '{}'",
                        location, name, raw
                    ),
                ));
                return;
            }
        },
        _ => Value::String(raw.to_string()),
    };

    validate_schema(
        schema,
        &coerced,
        &pointer,
        ViolationDirection::Request,
        location,
        violations,
    );
}

pub fn validate_schema(
    schema: &Schema,
    value: &Value,
    pointer: &str,
    direction: ViolationDirection,
    location: &str,
    violations: &mut Vec<Violation>,
) {
    if schema.is_cyclic_ref {
        return;
    }

    if value.is_null() && !schema.types.is_empty() {
        if !schema.allows_null() {
            violations.push(Violation::error(
                direction,
                location,
                pointer,
                "TYPE_MISMATCH",
                format_expected_types(&schema.types),
                "null",
                format!(
                    "Expected {} at '{}', got null",
                    format_expected_types(&schema.types),
                    display_pointer(pointer)
                ),
            ));
        }
        return;
    }

    // Const check
    if let Some(expected_const) = &schema.const_value
        && value != expected_const
    {
        violations.push(Violation::error(
            direction,
            location,
            pointer,
            "CONST_MISMATCH",
            expected_const.to_string(),
            value.to_string(),
            format!(
                "Value at '{}' must equal constant {}",
                display_pointer(pointer),
                expected_const
            ),
        ));
    }

    // Enum check
    if !schema.enum_values.is_empty() && !schema.enum_values.contains(value) {
        let allowed: Vec<String> = schema.enum_values.iter().map(ToString::to_string).collect();
        violations.push(Violation::error(
            direction,
            location,
            pointer,
            "ENUM_MISMATCH",
            format!("one of [{}]", allowed.join(", ")),
            value.to_string(),
            format!(
                "Value {} at '{}' is not in enum [{}]",
                value,
                display_pointer(pointer),
                allowed.join(", ")
            ),
        ));
    }

    // Type check
    if !schema.types.is_empty() && !matches_any_type(value, &schema.types) {
        let actual_type = json_type_name(value);
        violations.push(Violation::error(
            direction,
            location,
            pointer,
            "TYPE_MISMATCH",
            format_expected_types(&schema.types),
            actual_type,
            format!(
                "Type mismatch at '{}': expected {}, got {}",
                display_pointer(pointer),
                format_expected_types(&schema.types),
                actual_type
            ),
        ));
        return;
    }

    // Type-specific constraints
    match value {
        Value::Object(map) => {
            for req_field in &schema.required {
                if !map.contains_key(req_field) {
                    let field_ptr = join_pointer(pointer, req_field);
                    violations.push(Violation::error(
                        direction,
                        location,
                        field_ptr,
                        "MISSING_REQUIRED_FIELD",
                        format!("required property '{req_field}'"),
                        "(missing)",
                        format!(
                            "Missing required property '{}' at '{}'",
                            req_field,
                            display_pointer(pointer)
                        ),
                    ));
                }
            }

            for (key, val) in map {
                let field_ptr = join_pointer(pointer, key);
                if let Some(prop_schema) = schema.properties.get(key) {
                    validate_schema(
                        prop_schema,
                        val,
                        &field_ptr,
                        direction,
                        location,
                        violations,
                    );
                } else if let Some(ap) = &schema.additional_properties {
                    match ap {
                        AdditionalProperties::Allow => {}
                        AdditionalProperties::Deny => {
                            violations.push(Violation::error(
                                direction,
                                location,
                                field_ptr,
                                "ADDITIONAL_PROPERTY",
                                "no additional properties",
                                key,
                                format!(
                                    "Unexpected additional property '{}' at '{}'",
                                    key,
                                    display_pointer(pointer)
                                ),
                            ));
                        }
                        AdditionalProperties::Schema(ap_schema) => {
                            validate_schema(
                                ap_schema, val, &field_ptr, direction, location, violations,
                            );
                        }
                    }
                }
            }
        }
        Value::Array(arr) => {
            if let Some(min) = schema.min_items
                && arr.len() < min
            {
                violations.push(Violation::error(
                    direction,
                    location,
                    pointer,
                    "LENGTH_VIOLATION",
                    format!("at least {min} items"),
                    format!("{} items", arr.len()),
                    format!(
                        "Array at '{}' has {} items, minimum is {}",
                        display_pointer(pointer),
                        arr.len(),
                        min
                    ),
                ));
            }
            if let Some(max) = schema.max_items
                && arr.len() > max
            {
                violations.push(Violation::error(
                    direction,
                    location,
                    pointer,
                    "LENGTH_VIOLATION",
                    format!("at most {max} items"),
                    format!("{} items", arr.len()),
                    format!(
                        "Array at '{}' has {} items, maximum is {}",
                        display_pointer(pointer),
                        arr.len(),
                        max
                    ),
                ));
            }
            if schema.unique_items {
                for i in 0..arr.len() {
                    if arr[i + 1..].contains(&arr[i]) {
                        violations.push(Violation::error(
                            direction,
                            location,
                            pointer,
                            "UNIQUE_ITEMS_VIOLATION",
                            "unique items",
                            "duplicate item found",
                            format!(
                                "Array at '{}' contains duplicate items",
                                display_pointer(pointer)
                            ),
                        ));
                        break;
                    }
                }
            }
            if let Some(item_schema) = &schema.items {
                for (idx, item) in arr.iter().enumerate() {
                    let item_ptr = format!("{pointer}/{idx}");
                    validate_schema(
                        item_schema,
                        item,
                        &item_ptr,
                        direction,
                        location,
                        violations,
                    );
                }
            }
        }
        Value::String(s) => {
            let char_len = s.chars().count();
            if let Some(min) = schema.min_length
                && char_len < min
            {
                violations.push(Violation::error(
                    direction,
                    location,
                    pointer,
                    "LENGTH_VIOLATION",
                    format!("minLength {min}"),
                    format!("length {char_len}"),
                    format!(
                        "String at '{}' has length {}, minimum is {}",
                        display_pointer(pointer),
                        char_len,
                        min
                    ),
                ));
            }
            if let Some(max) = schema.max_length
                && char_len > max
            {
                violations.push(Violation::error(
                    direction,
                    location,
                    pointer,
                    "LENGTH_VIOLATION",
                    format!("maxLength {max}"),
                    format!("length {char_len}"),
                    format!(
                        "String at '{}' has length {}, maximum is {}",
                        display_pointer(pointer),
                        char_len,
                        max
                    ),
                ));
            }
            if let Some(pat) = &schema.pattern
                && let Ok(re) = Regex::new(pat)
                && !re.is_match(s)
            {
                violations.push(Violation::error(
                    direction,
                    location,
                    pointer,
                    "PATTERN_MISMATCH",
                    format!("pattern /{pat}/"),
                    s,
                    format!(
                        "String '{}' at '{}' does not match pattern /{}/",
                        s,
                        display_pointer(pointer),
                        pat
                    ),
                ));
            }
            if let Some(fmt) = schema.format.as_deref()
                && !validate_string_format(fmt, s)
            {
                violations.push(Violation::error(
                    direction,
                    location,
                    pointer,
                    "FORMAT_MISMATCH",
                    format!("format '{fmt}'"),
                    s,
                    format!(
                        "String '{}' at '{}' is not a valid '{}'",
                        s,
                        display_pointer(pointer),
                        fmt
                    ),
                ));
            }
        }
        Value::Number(num) => {
            if let Some(val) = num.as_f64() {
                if let Some(min) = schema.minimum
                    && val < min
                {
                    violations.push(Violation::error(
                        direction,
                        location,
                        pointer,
                        "RANGE_VIOLATION",
                        format!(">= {min}"),
                        val.to_string(),
                        format!(
                            "Number {} at '{}' is below minimum {}",
                            val,
                            display_pointer(pointer),
                            min
                        ),
                    ));
                }
                if let Some(ex_min) = schema.exclusive_minimum
                    && val <= ex_min
                {
                    violations.push(Violation::error(
                        direction,
                        location,
                        pointer,
                        "RANGE_VIOLATION",
                        format!("> {ex_min}"),
                        val.to_string(),
                        format!(
                            "Number {} at '{}' must be greater than {}",
                            val,
                            display_pointer(pointer),
                            ex_min
                        ),
                    ));
                }
                if let Some(max) = schema.maximum
                    && val > max
                {
                    violations.push(Violation::error(
                        direction,
                        location,
                        pointer,
                        "RANGE_VIOLATION",
                        format!("<= {max}"),
                        val.to_string(),
                        format!(
                            "Number {} at '{}' exceeds maximum {}",
                            val,
                            display_pointer(pointer),
                            max
                        ),
                    ));
                }
                if let Some(ex_max) = schema.exclusive_maximum
                    && val >= ex_max
                {
                    violations.push(Violation::error(
                        direction,
                        location,
                        pointer,
                        "RANGE_VIOLATION",
                        format!("< {ex_max}"),
                        val.to_string(),
                        format!(
                            "Number {} at '{}' must be less than {}",
                            val,
                            display_pointer(pointer),
                            ex_max
                        ),
                    ));
                }
                if let Some(mult) = schema.multiple_of
                    && mult > 0.0
                {
                    let quotient = val / mult;
                    if (quotient - quotient.round()).abs() > 1e-9 {
                        violations.push(Violation::error(
                            direction,
                            location,
                            pointer,
                            "MULTIPLE_OF_VIOLATION",
                            format!("multiple of {mult}"),
                            val.to_string(),
                            format!(
                                "Number {} at '{}' is not a multiple of {}",
                                val,
                                display_pointer(pointer),
                                mult
                            ),
                        ));
                    }
                }
            }
        }
        _ => {}
    }

    // Composition checks
    for sub in &schema.all_of {
        validate_schema(sub, value, pointer, direction, location, violations);
    }

    if !schema.any_of.is_empty() {
        let any_ok = schema.any_of.iter().any(|sub| {
            let mut sub_v = Vec::new();
            validate_schema(sub, value, pointer, direction, location, &mut sub_v);
            sub_v.is_empty()
        });
        if !any_ok {
            violations.push(Violation::error(
                direction,
                location,
                pointer,
                "ANY_OF_MISMATCH",
                format!("match at least one of {} schemas", schema.any_of.len()),
                json_type_name(value),
                format!(
                    "Value at '{}' did not match any schema in anyOf",
                    display_pointer(pointer)
                ),
            ));
        }
    }

    if !schema.one_of.is_empty() {
        let match_count = schema
            .one_of
            .iter()
            .filter(|sub| {
                let mut sub_v = Vec::new();
                validate_schema(sub, value, pointer, direction, location, &mut sub_v);
                sub_v.is_empty()
            })
            .count();
        if match_count != 1 {
            violations.push(Violation::error(
                direction,
                location,
                pointer,
                "ONE_OF_MISMATCH",
                "match exactly 1 schema in oneOf",
                format!("matched {match_count} schemas"),
                format!(
                    "Value at '{}' matched {} schemas in oneOf (expected exactly 1)",
                    display_pointer(pointer),
                    match_count
                ),
            ));
        }
    }

    if let Some(not_schema) = &schema.not {
        let mut sub_v = Vec::new();
        validate_schema(not_schema, value, pointer, direction, location, &mut sub_v);
        if sub_v.is_empty() {
            violations.push(Violation::error(
                direction,
                location,
                pointer,
                "NOT_VIOLATION",
                "must not match 'not' schema",
                value.to_string(),
                format!(
                    "Value at '{}' matched forbidden 'not' schema",
                    display_pointer(pointer)
                ),
            ));
        }
    }
}

fn matches_any_type(value: &Value, types: &[SchemaType]) -> bool {
    types.iter().any(|t| match t {
        SchemaType::Object => value.is_object(),
        SchemaType::Array => value.is_array(),
        SchemaType::String => value.is_string(),
        SchemaType::Integer => match value.as_i64() {
            Some(_) => true,
            None => value.as_u64().is_some(),
        },
        SchemaType::Number => value.is_number(),
        SchemaType::Boolean => value.is_boolean(),
        SchemaType::Null => value.is_null(),
    })
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn format_expected_types(types: &[SchemaType]) -> String {
    types
        .iter()
        .map(SchemaType::as_str)
        .collect::<Vec<_>>()
        .join(" | ")
}

fn validate_string_format(fmt: &str, value: &str) -> bool {
    match fmt {
        "uuid" => is_valid_uuid(value),
        "email" => is_valid_email(value),
        "date" => is_valid_date(value),
        "date-time" => is_valid_date_time(value),
        "ipv4" => value.parse::<std::net::Ipv4Addr>().is_ok(),
        "ipv6" => value.parse::<std::net::Ipv6Addr>().is_ok(),
        "uri" | "url" => is_valid_uri(value),
        _ => true,
    }
}

fn is_valid_uri(s: &str) -> bool {
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return false;
    }
    if let Some(after_slashes) = rest.strip_prefix("//") {
        !after_slashes.is_empty()
    } else {
        !rest.is_empty()
    }
}

fn is_valid_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_valid_email(s: &str) -> bool {
    if s.contains(' ') {
        return false;
    }
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn is_valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let Ok(year) = s[0..4].parse::<u16>() else {
        return false;
    };
    let Ok(month) = s[5..7].parse::<u8>() else {
        return false;
    };
    let Ok(day) = s[8..10].parse::<u8>() else {
        return false;
    };
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap =
                (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
            if leap { 29 } else { 28 }
        }
        _ => return false,
    };
    year >= 1 && (1..=max_day).contains(&day)
}

fn is_valid_date_time(s: &str) -> bool {
    let Some((date_part, time_part)) = s.split_once(['T', 't', ' ']) else {
        return false;
    };
    if !is_valid_date(date_part) || time_part.len() < 8 {
        return false;
    }
    let tb = time_part.as_bytes();
    if tb[2] != b':' || tb[5] != b':' {
        return false;
    }
    let Ok(hour) = time_part[0..2].parse::<u8>() else {
        return false;
    };
    let Ok(min) = time_part[3..5].parse::<u8>() else {
        return false;
    };
    let Ok(sec) = time_part[6..8].parse::<u8>() else {
        return false;
    };
    if hour > 23 || min > 59 || sec > 60 {
        return false;
    }
    // Must end with Z/z or +/-HH:MM timezone offset
    let rest = &time_part[8..];
    rest.ends_with('Z') || rest.ends_with('z') || rest.contains('+') || rest.contains('-')
}

fn find_header<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn find_matching_media_type<'a>(
    content: &'a BTreeMap<String, crate::openapi::MediaTypeSpec>,
    actual: &str,
) -> Option<(&'a str, &'a crate::openapi::MediaTypeSpec)> {
    if let Some((k, v)) = content.iter().find(|(k, _)| {
        k.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case(actual)
    }) {
        return Some((k.as_str(), v));
    }
    if let Some((actual_type, _)) = actual.split_once('/')
        && let Some((k, v)) = content.iter().find(|(k, _)| {
            k.as_str() == "*/*" || k.eq_ignore_ascii_case(&format!("{actual_type}/*"))
        })
    {
        return Some((k.as_str(), v));
    }
    None
}

fn is_json_media_type(mt: &str) -> bool {
    let base = mt
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    base == "application/json" || base.ends_with("+json") || base == "*/*"
}

fn join_pointer(base: &str, token: &str) -> String {
    format!("{base}/{}", escape_json_pointer(token))
}

fn escape_json_pointer(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn display_pointer(pointer: &str) -> &str {
    if pointer.is_empty() { "/" } else { pointer }
}
