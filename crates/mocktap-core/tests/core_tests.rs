use std::collections::BTreeMap;

use mocktap_core::{
    ContractDiff, ContractReport, EXAMPLE_DB_JSON, EXAMPLE_OPENAPI_YAML, HttpRequestData,
    HttpResponseData, JsonDb, MockConfig, OpenApiVersion, PreferOptions, REDACTED_PLACEHOLDER,
    RedactionConfig, RouteMatch, TrafficRecord, ViolationDirection, generate_mock_for_request,
    load_spec_from_str, validate_exchange, validate_request, validate_response,
};
use serde_json::json;

#[test]
fn loads_openapi_31_yaml_and_resolves_refs() {
    let spec = load_spec_from_str(EXAMPLE_OPENAPI_YAML).expect("valid OpenAPI 3.1 YAML");
    assert_eq!(spec.version, OpenApiVersion::V31("3.1.0".into()));
    assert_eq!(spec.title, "Mocktap Petstore API");
    assert_eq!(spec.operations.len(), 4);

    match spec.match_route("GET", "/pets/550e8400-e29b-41d4-a716-446655440000") {
        RouteMatch::Matched {
            operation,
            path_params,
        } => {
            assert_eq!(operation.operation_id.as_deref(), Some("getPetById"));
            assert_eq!(
                path_params.get("petId").map(String::as_str),
                Some("550e8400-e29b-41d4-a716-446655440000")
            );
        }
        other => panic!("expected Matched, got {other:?}"),
    }
}

#[test]
fn resolves_cyclic_refs_without_overflow_and_loads_openapi_30_json() {
    let spec_json = r##"{
      "openapi": "3.0.3",
      "info": { "title": "Recursive Tree API", "version": "1.0.0" },
      "paths": {
        "/nodes/{id}": {
          "get": {
            "responses": {
              "200": {
                "description": "ok",
                "content": {
                  "application/json": {
                    "schema": { "$ref": "#/components/schemas/TreeNode" }
                  }
                }
              }
            }
          }
        }
      },
      "components": {
        "schemas": {
          "TreeNode": {
            "type": "object",
            "required": ["id"],
            "properties": {
              "id": { "type": "string", "format": "uuid" },
              "parent": { "$ref": "#/components/schemas/TreeNode" },
              "children": {
                "type": "array",
                "items": { "$ref": "#/components/schemas/TreeNode" }
              }
            }
          }
        }
      }
    }"##;

    let spec = load_spec_from_str(spec_json).expect("cyclic $ref should load safely");
    assert_eq!(spec.version, OpenApiVersion::V30("3.0.3".into()));

    let resp = generate_mock_for_request(
        &spec,
        "GET",
        "/nodes/42",
        &BTreeMap::new(),
        &BTreeMap::new(),
        &MockConfig {
            dynamic: true,
            seed: 7,
        },
        0,
    );
    assert_eq!(resp.status, 200);
    let body = resp.body.expect("body present");
    assert!(body.get("id").and_then(|v| v.as_str()).is_some());
}

#[test]
fn route_precedence_static_beats_param_beats_wildcard() {
    let yaml = r#"
openapi: 3.0.3
info: { title: Precedence, version: "1.0" }
paths:
  /users/*:
    get:
      operationId: wildcardUser
      responses: { "200": { description: ok } }
  /users/{id}:
    get:
      operationId: paramUser
      responses: { "200": { description: ok } }
  /users/me:
    get:
      operationId: staticMe
      responses: { "200": { description: ok } }
  /users/{id}/orders/{orderId}:
    get:
      operationId: userOrder
      responses: { "200": { description: ok } }
"#;
    let spec = load_spec_from_str(yaml).unwrap();

    match spec.match_route("GET", "/users/me") {
        RouteMatch::Matched { operation, .. } => {
            assert_eq!(operation.operation_id.as_deref(), Some("staticMe"));
        }
        other => panic!("expected staticMe, got {other:?}"),
    }

    match spec.match_route("GET", "/users/123") {
        RouteMatch::Matched {
            operation,
            path_params,
        } => {
            assert_eq!(operation.operation_id.as_deref(), Some("paramUser"));
            assert_eq!(path_params.get("id").map(String::as_str), Some("123"));
        }
        other => panic!("expected paramUser, got {other:?}"),
    }

    match spec.match_route("GET", "/users/123/orders/ord%209") {
        RouteMatch::Matched {
            operation,
            path_params,
        } => {
            assert_eq!(operation.operation_id.as_deref(), Some("userOrder"));
            assert_eq!(
                path_params.get("orderId").map(String::as_str),
                Some("ord 9")
            );
        }
        other => panic!("expected userOrder, got {other:?}"),
    }

    match spec.match_route("GET", "/users/a/b/c") {
        RouteMatch::Matched { operation, .. } => {
            assert_eq!(operation.operation_id.as_deref(), Some("wildcardUser"));
        }
        other => panic!("expected wildcardUser, got {other:?}"),
    }

    match spec.match_route("POST", "/users/me") {
        RouteMatch::MethodNotAllowed { allowed } => {
            assert_eq!(allowed, vec!["GET".to_string()]);
        }
        other => panic!("expected MethodNotAllowed, got {other:?}"),
    }
}

#[test]
fn mock_generator_supports_examples_prefer_and_deterministic_dynamic_seed() {
    let spec = load_spec_from_str(EXAMPLE_OPENAPI_YAML).unwrap();

    // 1. Static mode uses media-type example
    let static_resp = generate_mock_for_request(
        &spec,
        "GET",
        "/pets",
        &BTreeMap::new(),
        &BTreeMap::new(),
        &MockConfig::default(),
        0,
    );
    assert_eq!(static_resp.status, 200);
    assert_eq!(
        static_resp.headers.get("X-Rate-Limit").map(String::as_str),
        Some("1000")
    );
    let arr = static_resp.body.unwrap();
    assert_eq!(arr[0]["name"], "Milo");

    // 2. Prefer header selects 404 + named example
    let mut headers = BTreeMap::new();
    headers.insert("Prefer".into(), "code=404, example=not_found".into());
    let err_resp = generate_mock_for_request(
        &spec,
        "GET",
        "/pets/550e8400-e29b-41d4-a716-446655440000",
        &headers,
        &BTreeMap::new(),
        &MockConfig::default(),
        0,
    );
    assert_eq!(err_resp.status, 404);
    assert_eq!(err_resp.body.unwrap()["code"], "NOT_FOUND");

    // 3. Query override `__code` / `__example`
    let mut query = BTreeMap::new();
    query.insert("__code".into(), "400".into());
    query.insert("__example".into(), "validation_error".into());
    let query_resp = generate_mock_for_request(
        &spec,
        "POST",
        "/pets",
        &BTreeMap::new(),
        &query,
        &MockConfig::default(),
        0,
    );
    assert_eq!(query_resp.status, 400);
    assert_eq!(query_resp.body.unwrap()["code"], "INVALID_PET");

    // 4. Dynamic mode with identical seed is 100% reproducible and validates against schema!
    let cfg = MockConfig {
        dynamic: true,
        seed: 1337,
    };
    let d1 = generate_mock_for_request(
        &spec,
        "GET",
        "/pets",
        &BTreeMap::new(),
        &BTreeMap::new(),
        &cfg,
        0,
    );
    let d2 = generate_mock_for_request(
        &spec,
        "GET",
        "/pets",
        &BTreeMap::new(),
        &BTreeMap::new(),
        &cfg,
        0,
    );
    assert_eq!(d1.body, d2.body);

    // Verify generated dynamic payload conforms to the OpenAPI response schema itself!
    let req_data = HttpRequestData {
        method: "GET".into(),
        path: "/pets".into(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: None,
        raw_body_present: false,
    };
    let resp_data = HttpResponseData {
        status: d1.status,
        headers: BTreeMap::from([("content-type".into(), "application/json".into())]),
        body: d1.body.clone(),
        raw_body_present: true,
    };
    let val = validate_response(&spec, &req_data, &resp_data);
    assert!(
        val.is_valid(),
        "dynamic mock must conform to schema, got violations: {:?}",
        val.violations
    );
}

#[test]
fn mock_generator_handles_composition_formats_and_bounds() {
    let yaml = r#"
openapi: 3.1.0
info: { title: Complex, version: "1.0" }
paths:
  /complex:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                allOf:
                  - type: object
                    required: [id, ip, birthDate, score, tag]
                    properties:
                      id: { type: string, format: uuid }
                      ip: { type: string, format: ipv4 }
                      birthDate: { type: string, format: date }
                      score: { type: integer, minimum: 50, maximum: 60 }
                      tag: { type: string, minLength: 8, maxLength: 10 }
                  - type: object
                    properties:
                      variant:
                        oneOf:
                          - type: string
                            enum: [alpha, beta]
                          - type: integer
                            minimum: 1
                            maximum: 5
"#;
    let spec = load_spec_from_str(yaml).unwrap();
    let resp = generate_mock_for_request(
        &spec,
        "GET",
        "/complex",
        &BTreeMap::new(),
        &BTreeMap::new(),
        &MockConfig {
            dynamic: true,
            seed: 99,
        },
        0,
    );
    let body = resp.body.unwrap();
    let score = body["score"].as_i64().unwrap();
    assert!((50..=60).contains(&score));
    let tag_len = body["tag"].as_str().unwrap().len();
    assert!((8..=10).contains(&tag_len));

    let req_data = HttpRequestData {
        method: "GET".into(),
        path: "/complex".into(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: None,
        raw_body_present: false,
    };
    let resp_data = HttpResponseData {
        status: 200,
        headers: BTreeMap::from([("content-type".into(), "application/json".into())]),
        body: Some(body),
        raw_body_present: true,
    };
    let validation = validate_response(&spec, &req_data, &resp_data);
    assert!(
        validation.is_valid(),
        "violations: {:?}",
        validation.violations
    );
}

#[test]
fn validator_catches_request_and_response_contract_violations() {
    let spec = load_spec_from_str(EXAMPLE_OPENAPI_YAML).unwrap();

    // Invalid query param type + invalid enum
    let bad_query_req = HttpRequestData {
        method: "GET".into(),
        path: "/pets".into(),
        query: BTreeMap::from([
            ("limit".into(), "not_an_int".into()),
            ("status".into(), "escaped".into()),
        ]),
        headers: BTreeMap::new(),
        body: None,
        raw_body_present: false,
    };
    let res = validate_request(&spec, &bad_query_req);
    assert!(!res.is_valid());
    assert!(
        res.violations
            .iter()
            .any(|v| v.code == "INVALID_PARAM_TYPE" && v.pointer == "/limit")
    );
    assert!(
        res.violations
            .iter()
            .any(|v| v.code == "ENUM_MISMATCH" && v.pointer == "/status")
    );

    // Invalid POST body: missing required `status`, invalid email format, age out of bounds
    let bad_post_req = HttpRequestData {
        method: "POST".into(),
        path: "/pets".into(),
        query: BTreeMap::new(),
        headers: BTreeMap::from([("Content-Type".into(), "application/json".into())]),
        body: Some(json!({
            "name": "A",
            "age": 99,
            "ownerEmail": "not-an-email"
        })),
        raw_body_present: true,
    };
    let post_res = validate_request(&spec, &bad_post_req);
    assert!(
        post_res
            .violations
            .iter()
            .any(|v| v.code == "MISSING_REQUIRED_FIELD" && v.pointer == "/status")
    );
    assert!(
        post_res
            .violations
            .iter()
            .any(|v| v.code == "LENGTH_VIOLATION" && v.pointer == "/name")
    );
    assert!(
        post_res
            .violations
            .iter()
            .any(|v| v.code == "RANGE_VIOLATION" && v.pointer == "/age")
    );
    assert!(
        post_res
            .violations
            .iter()
            .any(|v| v.code == "FORMAT_MISMATCH" && v.pointer == "/ownerEmail")
    );

    // Invalid response: undocumented status 418
    let ok_req = HttpRequestData {
        method: "GET".into(),
        path: "/pets".into(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: None,
        raw_body_present: false,
    };
    let resp_418 = HttpResponseData {
        status: 418,
        headers: BTreeMap::new(),
        body: None,
        raw_body_present: false,
    };
    let r_res = validate_response(&spec, &ok_req, &resp_418);
    assert!(r_res.violations.iter().any(|v| {
        v.direction == ViolationDirection::Response && v.code == "UNDOCUMENTED_STATUS"
    }));

    // Invalid response body with nested JSON Pointer & OpenAPI 3.1 nullable array check
    let bad_resp = HttpResponseData {
        status: 200,
        headers: BTreeMap::from([("content-type".into(), "application/json".into())]),
        body: Some(json!([
            {
                "id": "550e8400-e29b-41d4-a716-446655440000",
                "name": "Milo",
                "status": "available",
                "website": null
            },
            {
                "id": "bad-uuid",
                "name": 123,
                "status": "available"
            }
        ])),
        raw_body_present: true,
    };
    let body_res = validate_response(&spec, &ok_req, &bad_resp);
    assert!(
        !body_res
            .violations
            .iter()
            .any(|v| v.pointer == "/0/website")
    );
    assert!(
        body_res
            .violations
            .iter()
            .any(|v| v.pointer == "/1/id" && v.code == "FORMAT_MISMATCH")
    );
    assert!(
        body_res
            .violations
            .iter()
            .any(|v| v.pointer == "/1/name" && v.code == "TYPE_MISMATCH")
    );

    // Exchange + ContractReport Markdown generation
    let mut rec = TrafficRecord {
        timestamp: "2026-01-01T00:00:00Z".into(),
        method: "GET".into(),
        path: "/pets".into(),
        query: BTreeMap::new(),
        request_headers: BTreeMap::new(),
        request_body: None,
        status: 200,
        response_headers: BTreeMap::from([("content-type".into(), "application/json".into())]),
        response_body: bad_resp.body,
        latency_ms: 1.5,
        violations: Vec::new(),
    };
    rec.violations = validate_exchange(&spec, &rec).violations;
    let report = ContractReport::from_records(&spec, &[rec]);
    assert_eq!(report.total_requests, 1);
    assert_eq!(report.requests_with_violations, 1);
    assert!(report.to_markdown().contains("FORMAT_MISMATCH"));
}

#[test]
fn prefer_parser_combines_header_and_query_overrides() {
    let headers = BTreeMap::from([("Prefer".into(), "code=404, example=missing".into())]);
    let query = BTreeMap::from([
        ("__code".into(), "500".into()),
        ("__dynamic".into(), "true".into()),
    ]);
    let prefer = PreferOptions::from_request(&headers, &query);
    assert_eq!(prefer.code, Some(500));
    assert_eq!(prefer.example.as_deref(), Some("missing"));
    assert_eq!(prefer.dynamic, Some(true));
}

#[test]
fn jsondb_full_crud_filtering_sorting_pagination_search_and_readonly() {
    let mut db = JsonDb::from_str(EXAMPLE_DB_JSON, false).unwrap();

    // Filtering + Sorting + X-Total-Count
    let query = BTreeMap::from([
        ("author".into(), "alice".into()),
        ("_sort".into(), "views".into()),
        ("_order".into(), "desc".into()),
    ]);
    let list = db.handle_request("GET", "/posts", &query, None);
    assert_eq!(list.status, 200);
    assert_eq!(
        list.headers.get("X-Total-Count").map(String::as_str),
        Some("2")
    );
    let items = list.body.as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], 3);
    assert_eq!(items[1]["id"], 1);

    // Pagination
    let page_q = BTreeMap::from([
        ("_sort".into(), "id".into()),
        ("_page".into(), "2".into()),
        ("_limit".into(), "2".into()),
    ]);
    let page = db.handle_request("GET", "/posts", &page_q, None);
    assert_eq!(
        page.headers.get("X-Total-Count").map(String::as_str),
        Some("4")
    );
    let p_items = page.body.as_array().unwrap();
    assert_eq!(p_items.len(), 2);
    assert_eq!(p_items[0]["id"], 3);

    // Full-text search
    let search_q = BTreeMap::from([("q".into(), "rust".into())]);
    let search = db.handle_request("GET", "/posts", &search_q, None);
    assert_eq!(search.body.as_array().unwrap().len(), 1);
    assert_eq!(search.body[0]["id"], 1);

    // Operator filter `_gte`
    let gte_q = BTreeMap::from([("views_gte".into(), "1000".into())]);
    let gte = db.handle_request("GET", "/posts", &gte_q, None);
    assert_eq!(gte.body.as_array().unwrap().len(), 2);

    // POST creates auto-incremented ID
    let created = db.handle_request(
        "POST",
        "/posts",
        &BTreeMap::new(),
        Some(json!({ "title": "New post", "author": "diana", "views": 10 })),
    );
    assert_eq!(created.status, 201);
    assert!(created.mutated);
    assert_eq!(created.body["id"], 5);
    assert_eq!(
        created.headers.get("Location").map(String::as_str),
        Some("/posts/5")
    );

    // PATCH merges fields preserving id
    let patched = db.handle_request(
        "PATCH",
        "/posts/5",
        &BTreeMap::new(),
        Some(json!({ "views": 99 })),
    );
    assert_eq!(patched.status, 200);
    assert_eq!(patched.body["title"], "New post");
    assert_eq!(patched.body["views"], 99);

    // PUT replaces object preserving id
    let replaced = db.handle_request(
        "PUT",
        "/posts/5",
        &BTreeMap::new(),
        Some(json!({ "title": "Replaced" })),
    );
    assert_eq!(replaced.status, 200);
    assert_eq!(replaced.body["id"], 5);
    assert_eq!(replaced.body["title"], "Replaced");
    assert!(replaced.body.get("author").is_none());

    // DELETE removes record
    let deleted = db.handle_request("DELETE", "/posts/5", &BTreeMap::new(), None);
    assert_eq!(deleted.status, 200);
    assert_eq!(
        db.handle_request("GET", "/posts/5", &BTreeMap::new(), None)
            .status,
        404
    );

    // Singleton object resource
    let prof = db.handle_request(
        "PATCH",
        "/profile",
        &BTreeMap::new(),
        Some(json!({ "version": "0.2.0" })),
    );
    assert_eq!(prof.status, 200);
    assert_eq!(prof.body["version"], "0.2.0");

    // Read-only mode blocks mutations
    let mut ro = JsonDb::from_str(EXAMPLE_DB_JSON, true).unwrap();
    let blocked = ro.handle_request(
        "POST",
        "/posts",
        &BTreeMap::new(),
        Some(json!({ "title": "x" })),
    );
    assert_eq!(blocked.status, 403);
}

#[test]
fn validator_handles_openapi_30_and_31_edge_cases_and_header_coercion() {
    let yaml = r#"
openapi: 3.1.0
info: { title: Edge Cases, version: "1.0.0" }
paths:
  /items:
    post:
      parameters:
        - name: X-Retry-Count
          in: header
          required: true
          schema:
            type: integer
            minimum: 0
            maximum: 5
        - name: dryRun
          in: query
          schema:
            type: boolean
        - name: ratio
          in: query
          schema:
            type: number
            minimum: 0.0
            maximum: 1.0
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              additionalProperties: false
              required: [sku, tags, price]
              properties:
                sku:
                  type: string
                  pattern: "^[A-Z]{3}-[0-9]{4}$"
                note30:
                  type: string
                  nullable: true
                note31:
                  type: ["string", "null"]
                tags:
                  type: array
                  minItems: 1
                  maxItems: 3
                  uniqueItems: true
                  items:
                    type: string
                price:
                  type: integer
                  multipleOf: 5
                homepage:
                  type: string
                  format: uri
                birthDate:
                  type: string
                  format: date
                choice:
                  oneOf:
                    - type: string
                    - type: integer
                nullableUnion:
                  anyOf:
                    - type: string
                    - type: "null"
      responses:
        "200":
          description: ok
"#;

    let spec = load_spec_from_str(yaml).unwrap();

    // Valid request with coerced header + query + nullable 3.0/3.1 + valid formats
    let valid_req = HttpRequestData {
        method: "POST".into(),
        path: "/items".into(),
        query: BTreeMap::from([
            ("dryRun".into(), "true".into()),
            ("ratio".into(), "0.5".into()),
        ]),
        headers: BTreeMap::from([
            ("x-retry-count".into(), "3".into()),
            ("Content-Type".into(), "application/json".into()),
        ]),
        body: Some(json!({
            "sku": "ABC-1234",
            "note30": null,
            "note31": null,
            "tags": ["rust", "openapi"],
            "price": 25,
            "homepage": "https://mocktap.dev/docs",
            "birthDate": "2024-02-29",
            "choice": 42,
            "nullableUnion": null
        })),
        raw_body_present: true,
    };
    let ok = validate_request(&spec, &valid_req);
    assert!(ok.is_valid(), "expected valid, got {:?}", ok.violations);

    // Invalid request hitting every edge case
    let bad_req = HttpRequestData {
        method: "POST".into(),
        path: "/items".into(),
        query: BTreeMap::from([
            ("dryRun".into(), "maybe".into()),
            ("ratio".into(), "2.5".into()),
        ]),
        headers: BTreeMap::from([
            ("X-Retry-Count".into(), "9".into()),
            ("Content-Type".into(), "application/json".into()),
        ]),
        body: Some(json!({
            "sku": "bad-sku",
            "tags": ["dup", "dup"],
            "price": 7,
            "homepage": "not a uri",
            "birthDate": "2025-02-29",
            "choice": true,
            "nullableUnion": 123,
            "extraField": "forbidden"
        })),
        raw_body_present: true,
    };
    let res = validate_request(&spec, &bad_req);
    let codes: Vec<&str> = res.violations.iter().map(|v| v.code.as_str()).collect();
    assert!(codes.contains(&"INVALID_PARAM_TYPE"), "codes: {codes:?}");
    assert!(codes.contains(&"RANGE_VIOLATION"), "codes: {codes:?}");
    assert!(codes.contains(&"PATTERN_MISMATCH"), "codes: {codes:?}");
    assert!(
        codes.contains(&"UNIQUE_ITEMS_VIOLATION"),
        "codes: {codes:?}"
    );
    assert!(codes.contains(&"MULTIPLE_OF_VIOLATION"), "codes: {codes:?}");
    assert!(codes.contains(&"FORMAT_MISMATCH"), "codes: {codes:?}");
    assert!(codes.contains(&"ONE_OF_MISMATCH"), "codes: {codes:?}");
    assert!(codes.contains(&"ANY_OF_MISMATCH"), "codes: {codes:?}");
    assert!(codes.contains(&"ADDITIONAL_PROPERTY"), "codes: {codes:?}");
}

#[test]
fn redaction_masks_sensitive_headers_query_and_nested_json_fields() {
    let cfg = RedactionConfig::enabled_with_extra(vec!["x-internal-key".into(), "taxId".into()]);
    let headers = BTreeMap::from([
        ("Authorization".into(), "Bearer secret-jwt".into()),
        ("X-Internal-Key".into(), "top-secret".into()),
        ("Content-Type".into(), "application/json".into()),
    ]);
    let red_h = cfg.redact_headers(&headers);
    assert_eq!(red_h["Authorization"], REDACTED_PLACEHOLDER);
    assert_eq!(red_h["X-Internal-Key"], REDACTED_PLACEHOLDER);
    assert_eq!(red_h["Content-Type"], "application/json");

    let query = BTreeMap::from([
        ("api_key".into(), "k123".into()),
        ("page".into(), "1".into()),
    ]);
    let red_q = cfg.redact_query(&query);
    assert_eq!(red_q["api_key"], REDACTED_PLACEHOLDER);
    assert_eq!(red_q["page"], "1");

    let payload = json!({
        "user": {
            "name": "Alice",
            "password": "hunter2",
            "user_token": "tok_abc",
            "taxId": "123-45-6789"
        },
        "items": [{ "secret": "s1", "label": "public" }]
    });
    let red_j = cfg.redact_json(&payload);
    assert_eq!(red_j["user"]["name"], "Alice");
    assert_eq!(red_j["user"]["password"], REDACTED_PLACEHOLDER);
    assert_eq!(red_j["user"]["user_token"], REDACTED_PLACEHOLDER);
    assert_eq!(red_j["user"]["taxId"], REDACTED_PLACEHOLDER);
    assert_eq!(red_j["items"][0]["secret"], REDACTED_PLACEHOLDER);
    assert_eq!(red_j["items"][0]["label"], "public");
}

#[test]
fn contract_diff_and_junit_github_outputs_detect_regressions_and_fixes() {
    let spec = load_spec_from_str(EXAMPLE_OPENAPI_YAML).unwrap();

    let make_rec = |status: u16, body: serde_json::Value| {
        let mut r = TrafficRecord {
            timestamp: "2026-01-01T00:00:00Z".into(),
            method: "GET".into(),
            path: "/pets".into(),
            query: BTreeMap::new(),
            request_headers: BTreeMap::new(),
            request_body: None,
            status,
            response_headers: BTreeMap::from([("content-type".into(), "application/json".into())]),
            response_body: Some(body),
            latency_ms: 1.0,
            violations: Vec::new(),
        };
        r.violations = validate_exchange(&spec, &r).violations;
        r
    };

    let baseline = ContractReport::from_records(&spec, &[make_rec(418, json!({}))]);
    let current = ContractReport::from_records(
        &spec,
        &[make_rec(200, json!([{ "id": "bad", "name": "Milo" }]))],
    );

    assert!(
        current
            .to_junit_xml()
            .contains("<failure type=\"MISSING_REQUIRED_FIELD\"")
    );
    assert!(
        current
            .to_github_annotations()
            .contains("::error title=OpenAPI response violation")
    );

    let diff = ContractDiff::compare(&baseline, &current);
    assert!(diff.has_regressions());
    assert_eq!(diff.resolved.len(), 1);
    assert!(diff.added.len() >= 2);
    assert!(diff.to_junit_xml().contains("failures="));
    assert!(
        diff.to_github_annotations()
            .contains("::error title=New contract violation")
    );
    assert!(diff.to_markdown().contains("## Regressions"));
    assert!(diff.to_markdown().contains("## Resolved"));
}
