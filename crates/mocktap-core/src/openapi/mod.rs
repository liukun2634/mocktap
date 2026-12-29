pub mod loader;
pub mod router;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use loader::{load_spec_from_file, load_spec_from_str};
pub use router::{CompiledRouter, RouteMatch, RouteSummary};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpenApiVersion {
    V30(String),
    V31(String),
}

impl OpenApiVersion {
    pub fn as_str(&self) -> &str {
        match self {
            Self::V30(s) | Self::V31(s) => s,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenApiSpec {
    pub version: OpenApiVersion,
    pub title: String,
    pub api_version: String,
    pub base_paths: Vec<String>,
    pub operations: Vec<Operation>,
    pub router: CompiledRouter,
}

impl OpenApiSpec {
    pub fn match_route(&self, method: &str, path: &str) -> RouteMatch<'_> {
        self.router
            .match_route(&self.operations, method, path, &self.base_paths)
    }

    pub fn route_summaries(&self) -> Vec<RouteSummary> {
        self.operations
            .iter()
            .map(|op| RouteSummary {
                method: op.method.clone(),
                path: op.path.clone(),
                operation_id: op.operation_id.clone(),
                summary: op.summary.clone(),
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct Operation {
    pub method: String,
    pub path: String,
    pub operation_id: Option<String>,
    pub summary: Option<String>,
    pub parameters: Vec<Parameter>,
    pub request_body: Option<RequestBodySpec>,
    pub responses: BTreeMap<String, ResponseSpec>,
}

impl Operation {
    /// Finds the response specification matching a status code:
    /// exact status code -> `NXX` range (e.g. `2XX`) -> `default`.
    pub fn find_response(&self, status: u16) -> Option<(&str, &ResponseSpec)> {
        let exact = status.to_string();
        if let Some((k, v)) = self.responses.get_key_value(&exact) {
            return Some((k.as_str(), v));
        }
        let range = format!("{}XX", status / 100);
        if let Some((k, v)) = self.responses.get_key_value(&range) {
            return Some((k.as_str(), v));
        }
        let range_lower = format!("{}xx", status / 100);
        if let Some((k, v)) = self.responses.get_key_value(&range_lower) {
            return Some((k.as_str(), v));
        }
        self.responses
            .get_key_value("default")
            .map(|(k, v)| (k.as_str(), v))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamLocation {
    Path,
    Query,
    Header,
    Cookie,
}

impl ParamLocation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Query => "query",
            Self::Header => "header",
            Self::Cookie => "cookie",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Parameter {
    pub name: String,
    pub location: ParamLocation,
    pub required: bool,
    pub schema: Option<Schema>,
    pub example: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct RequestBodySpec {
    pub required: bool,
    pub content: BTreeMap<String, MediaTypeSpec>,
}

#[derive(Debug, Clone)]
pub struct ResponseSpec {
    pub description: String,
    pub headers: BTreeMap<String, HeaderSpec>,
    pub content: BTreeMap<String, MediaTypeSpec>,
}

#[derive(Debug, Clone)]
pub struct HeaderSpec {
    pub required: bool,
    pub schema: Option<Schema>,
    pub example: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct MediaTypeSpec {
    pub schema: Option<Schema>,
    pub example: Option<Value>,
    pub examples: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SchemaType {
    Object,
    Array,
    String,
    Integer,
    Number,
    Boolean,
    Null,
}

impl SchemaType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Array => "array",
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Null => "null",
        }
    }
}

#[derive(Debug, Clone)]
pub enum AdditionalProperties {
    Allow,
    Deny,
    Schema(Box<Schema>),
}

#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub types: Vec<SchemaType>,
    pub nullable: bool,
    pub format: Option<String>,
    pub default: Option<Value>,
    pub example: Option<Value>,
    pub examples: Vec<Value>,
    pub const_value: Option<Value>,
    pub enum_values: Vec<Value>,
    pub properties: BTreeMap<String, Schema>,
    pub required: Vec<String>,
    pub additional_properties: Option<AdditionalProperties>,
    pub items: Option<Box<Schema>>,
    pub min_items: Option<usize>,
    pub max_items: Option<usize>,
    pub unique_items: bool,
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
    pub pattern: Option<String>,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub exclusive_minimum: Option<f64>,
    pub exclusive_maximum: Option<f64>,
    pub multiple_of: Option<f64>,
    pub all_of: Vec<Schema>,
    pub one_of: Vec<Schema>,
    pub any_of: Vec<Schema>,
    pub not: Option<Box<Schema>>,
    pub is_cyclic_ref: bool,
}

impl Schema {
    pub fn primary_type(&self) -> Option<SchemaType> {
        self.types
            .iter()
            .copied()
            .find(|t| *t != SchemaType::Null)
            .or_else(|| self.types.first().copied())
    }

    pub fn allows_null(&self) -> bool {
        self.nullable || self.types.contains(&SchemaType::Null)
    }

    pub fn inferred_type(&self) -> Option<SchemaType> {
        if let Some(t) = self.primary_type() {
            return Some(t);
        }
        if !self.properties.is_empty() || !self.required.is_empty() {
            return Some(SchemaType::Object);
        }
        if self.items.is_some() {
            return Some(SchemaType::Array);
        }
        None
    }
}
