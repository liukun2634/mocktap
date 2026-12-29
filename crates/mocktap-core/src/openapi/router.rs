use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::openapi::Operation;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteSummary {
    pub method: String,
    pub path: String,
    pub operation_id: Option<String>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone)]
enum Segment {
    Static(String),
    Param(String),
    Wildcard,
}

#[derive(Debug, Clone)]
struct CompiledRoute {
    op_index: usize,
    method: String,
    segments: Vec<Segment>,
    /// Precedence score per segment: static (3) > param (2) > wildcard (1).
    precedence: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct CompiledRouter {
    routes: Vec<CompiledRoute>,
}

#[derive(Debug)]
pub enum RouteMatch<'a> {
    Matched {
        operation: &'a Operation,
        path_params: BTreeMap<String, String>,
    },
    MethodNotAllowed {
        allowed: Vec<String>,
    },
    NotFound,
}

impl CompiledRouter {
    pub fn compile(operations: &[Operation]) -> Self {
        let mut routes: Vec<CompiledRoute> = operations
            .iter()
            .enumerate()
            .map(|(op_index, op)| {
                let segments = parse_template_segments(&op.path);
                let precedence = segments
                    .iter()
                    .map(|seg| match seg {
                        Segment::Static(_) => 3,
                        Segment::Param(_) => 2,
                        Segment::Wildcard => 1,
                    })
                    .collect();
                CompiledRoute {
                    op_index,
                    method: op.method.to_ascii_uppercase(),
                    segments,
                    precedence,
                }
            })
            .collect();

        // Sort deterministically: higher precedence first, longer static specificity first,
        // then lexical path/method for full reproducibility.
        routes.sort_by(|a, b| {
            b.precedence
                .cmp(&a.precedence)
                .then_with(|| b.segments.len().cmp(&a.segments.len()))
                .then_with(|| a.op_index.cmp(&b.op_index))
        });

        Self { routes }
    }

    pub fn match_route<'a>(
        &self,
        operations: &'a [Operation],
        method: &str,
        raw_path: &str,
        base_paths: &[String],
    ) -> RouteMatch<'a> {
        let path_only = raw_path.split('?').next().unwrap_or(raw_path);
        let method_upper = method.to_ascii_uppercase();

        if let m @ (RouteMatch::Matched { .. } | RouteMatch::MethodNotAllowed { .. }) =
            self.match_normalized(operations, &method_upper, path_only)
        {
            return m;
        }

        // Fallback: strip configured OpenAPI `servers[].url` base path if present
        for base in base_paths {
            if let Some(stripped) = path_only.strip_prefix(base.as_str())
                && (stripped.is_empty() || stripped.starts_with('/'))
            {
                let candidate = if stripped.is_empty() { "/" } else { stripped };
                let res = self.match_normalized(operations, &method_upper, candidate);
                if !matches!(res, RouteMatch::NotFound) {
                    return res;
                }
            }
        }

        RouteMatch::NotFound
    }

    fn match_normalized<'a>(
        &self,
        operations: &'a [Operation],
        method_upper: &str,
        path: &str,
    ) -> RouteMatch<'a> {
        let req_segments = split_request_segments(path);
        let mut allowed_methods: Vec<String> = Vec::new();

        for route in &self.routes {
            if let Some(params) = match_segments(&route.segments, &req_segments) {
                if route.method == method_upper {
                    return RouteMatch::Matched {
                        operation: &operations[route.op_index],
                        path_params: params,
                    };
                }
                if !allowed_methods.contains(&route.method) {
                    allowed_methods.push(route.method.clone());
                }
            }
        }

        if !allowed_methods.is_empty() {
            allowed_methods.sort();
            RouteMatch::MethodNotAllowed {
                allowed: allowed_methods,
            }
        } else {
            RouteMatch::NotFound
        }
    }
}

fn parse_template_segments(template: &str) -> Vec<Segment> {
    template
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|part| {
            if part == "*" {
                Segment::Wildcard
            } else if part.starts_with('{') && part.ends_with('}') && part.len() > 2 {
                Segment::Param(part[1..part.len() - 1].to_string())
            } else {
                Segment::Static(part.to_string())
            }
        })
        .collect()
}

fn split_request_segments(path: &str) -> Vec<String> {
    path.trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect()
}

fn match_segments(template: &[Segment], request: &[String]) -> Option<BTreeMap<String, String>> {
    let mut params = BTreeMap::new();
    let mut r_idx = 0;

    for (t_idx, seg) in template.iter().enumerate() {
        match seg {
            Segment::Wildcard => {
                // Wildcard consumes remaining segments if it's the last segment, or one segment otherwise.
                if t_idx == template.len() - 1 {
                    return Some(params);
                }
                if r_idx >= request.len() {
                    return None;
                }
                r_idx += 1;
            }
            Segment::Static(expected) => {
                if request.get(r_idx).map(String::as_str) != Some(expected.as_str()) {
                    return None;
                }
                r_idx += 1;
            }
            Segment::Param(name) => {
                let val = request.get(r_idx)?;
                params.insert(name.clone(), val.clone());
                r_idx += 1;
            }
        }
    }

    if r_idx == request.len() {
        Some(params)
    } else {
        None
    }
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
