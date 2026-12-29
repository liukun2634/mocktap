#![forbid(unsafe_code)]

pub mod diff;
pub mod error;
pub mod examples;
pub mod jsondb;
pub mod mock;
pub mod openapi;
pub mod prng;
pub mod redact;
pub mod validator;

pub use diff::{ContractDiff, GroupCountDelta};
pub use error::{MocktapError, Result};
pub use examples::{EXAMPLE_DB_JSON, EXAMPLE_OPENAPI_YAML};
pub use jsondb::{CollectionSummary, JsonDb, JsonDbResponse};
pub use mock::{
    GeneratedMockResponse, MockConfig, PreferOptions, generate_mock_for_operation,
    generate_mock_for_request, generate_value_from_schema,
};
pub use openapi::{
    CompiledRouter, OpenApiSpec, OpenApiVersion, Operation, ParamLocation, Parameter, RouteMatch,
    RouteSummary, Schema, SchemaType, load_spec_from_file, load_spec_from_str,
};
pub use redact::{REDACTED_PLACEHOLDER, RedactionConfig};
pub use validator::{
    ContractReport, EndpointViolationGroup, HttpRequestData, HttpResponseData, Severity,
    TrafficRecord, ValidationResult, Violation, ViolationDirection, validate_exchange,
    validate_request, validate_response, validate_schema,
};
