use std::collections::BTreeMap;

use serde_json::Value;

pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

const DEFAULT_SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "x-access-token",
    "x-csrf-token",
];

const DEFAULT_SENSITIVE_FIELDS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "secret",
    "client_secret",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "api_key",
    "apikey",
    "private_key",
    "authorization",
    "ssn",
    "credit_card",
    "card_number",
    "cvv",
];

#[derive(Debug, Clone, Default)]
pub struct RedactionConfig {
    pub enabled: bool,
    pub extra_fields: Vec<String>,
}

impl RedactionConfig {
    pub fn enabled_with_extra(extra_fields: Vec<String>) -> Self {
        Self {
            enabled: true,
            extra_fields: extra_fields
                .into_iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }

    pub fn is_sensitive_header(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        DEFAULT_SENSITIVE_HEADERS.contains(&lower.as_str())
            || self.extra_fields.iter().any(|f| f == &lower)
    }

    pub fn is_sensitive_field(&self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        DEFAULT_SENSITIVE_FIELDS
            .iter()
            .any(|s| lower == *s || lower.ends_with(&format!("_{s}")))
            || self.extra_fields.iter().any(|f| f == &lower)
    }

    pub fn redact_headers(&self, headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        if !self.enabled {
            return headers.clone();
        }
        headers
            .iter()
            .map(|(k, v)| {
                if self.is_sensitive_header(k) {
                    (k.clone(), REDACTED_PLACEHOLDER.to_string())
                } else {
                    (k.clone(), v.clone())
                }
            })
            .collect()
    }

    pub fn redact_query(&self, query: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        if !self.enabled {
            return query.clone();
        }
        query
            .iter()
            .map(|(k, v)| {
                if self.is_sensitive_field(k) {
                    (k.clone(), REDACTED_PLACEHOLDER.to_string())
                } else {
                    (k.clone(), v.clone())
                }
            })
            .collect()
    }

    pub fn redact_json(&self, value: &Value) -> Value {
        if !self.enabled {
            return value.clone();
        }
        match value {
            Value::Object(map) => {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (k, v) in map {
                    if self.is_sensitive_field(k) {
                        out.insert(k.clone(), Value::String(REDACTED_PLACEHOLDER.to_string()));
                    } else {
                        out.insert(k.clone(), self.redact_json(v));
                    }
                }
                Value::Object(out)
            }
            Value::Array(arr) => Value::Array(arr.iter().map(|v| self.redact_json(v)).collect()),
            other => other.clone(),
        }
    }
}
