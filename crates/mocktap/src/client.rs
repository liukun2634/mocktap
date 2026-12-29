use std::collections::BTreeMap;

use anyhow::Context;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

#[derive(Clone)]
pub struct UpstreamClient {
    inner: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

pub struct UpstreamResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl UpstreamClient {
    pub fn new() -> anyhow::Result<Self> {
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        // Use ring + webpki-roots for zero-CMake cross-platform static builds.
        #[allow(deprecated)]
        let https = HttpsConnectorBuilder::new()
            .with_webpki_roots()
            .https_or_http()
            .enable_http1()
            .wrap_connector(http);
        let inner = Client::builder(TokioExecutor::new()).build(https);
        Ok(Self { inner })
    }

    pub async fn send(
        &self,
        method: Method,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Bytes,
    ) -> anyhow::Result<UpstreamResponse> {
        let uri: Uri = url
            .parse()
            .with_context(|| format!("invalid upstream URI '{url}'"))?;

        let mut builder = hyper::Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                builder = builder.header(hn, hv);
            }
        }

        let req = builder
            .body(Full::new(body))
            .context("failed to build upstream HTTP request")?;
        let resp = self
            .inner
            .request(req)
            .await
            .with_context(|| format!("upstream request to '{url}' failed"))?;

        let status = resp.status();
        let resp_headers = resp.headers().clone();
        let collected = resp
            .into_body()
            .collect()
            .await
            .context("failed to read upstream response body")?;

        Ok(UpstreamResponse {
            status,
            headers: resp_headers,
            body: collected.to_bytes(),
        })
    }
}
