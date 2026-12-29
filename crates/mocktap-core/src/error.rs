use thiserror::Error;

#[derive(Debug, Error)]
pub enum MocktapError {
    #[error("failed to read file '{path}': {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse OpenAPI specification: {0}")]
    ParseSpec(String),

    #[error("invalid OpenAPI specification: {0}")]
    InvalidSpec(String),

    #[error("failed to resolve $ref '{reference}': {reason}")]
    RefResolution { reference: String, reason: String },

    #[error("invalid json-server database: {0}")]
    InvalidDb(String),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, MocktapError>;
