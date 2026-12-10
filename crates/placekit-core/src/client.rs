//! The async Places API (New) client.
//!
//! The client owns a `reqwest` client configured with rustls and a timeout.
//! It deliberately ignores proxy environment variables: connections to the
//! Places API are direct, which keeps behavior identical on a laptop, in CI,
//! and against a local stub server (used by the test suite through
//! [`ClientBuilder::base_url`]).

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;

use crate::errors::{transport_class, Error};
use crate::mask::FieldMask;
use crate::models::{
    AutocompleteRequest, AutocompleteResponse, Circle, EvOptions, LatLng, NearbySearchRequest,
    PhotoMedia, PhotoMediaJson, PhotoResponse, Place, SearchResponse, TextSearchRequest, Viewport,
    WireFloat,
};

/// Default endpoint root for the Places API (New).
pub const DEFAULT_BASE_URL: &str = "https://places.googleapis.com/v1";

/// Default cap on a single response body, 32 MiB. Legitimate Places
/// responses are orders of magnitude smaller; the cap exists so a
/// broken or hostile endpoint cannot grow memory without bound.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Default per-request timeout, ten seconds.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Cap on error response bodies. Error bodies are read only to build
/// the error message, which is itself capped, so they stop early.
const ERROR_BODY_CAP: usize = 256 * 1024;

/// Cap on the redirects one photo fetch follows, each screened
/// before it is followed (audit A50-075. The constant lived inside
/// fetch_photo, where a census of this block missed it).
const MAX_PHOTO_REDIRECTS: u32 = 10;

const API_KEY_HEADER: &str = "x-goog-api-key";
const FIELD_MASK_HEADER: &str = "x-goog-fieldmask";
const USER_AGENT: &str = concat!("placekit/", env!("CARGO_PKG_VERSION"), " (rust core)");

/// Metadata recorded for one HTTP attempt.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestMeta {
    pub status_code: Option<u16>,
    pub request_id: Option<String>,
    pub latency_ms: f64,
}

/// Builder for [`Client`].
#[derive(Clone)]
pub struct ClientBuilder {
    api_key: String,
    base_url: String,
    timeout: Duration,
    max_response_bytes: usize,
    proxy: Option<String>,
}

fn redacted_proxy_debug(proxy: &Option<String>) -> Option<String> {
    proxy.as_deref().map(|raw| {
        if let Ok(mut parsed) = reqwest::Url::parse(raw) {
            if !parsed.username().is_empty() || parsed.password().is_some() {
                let _ = parsed.set_username("redacted");
                let _ = parsed.set_password(Some("redacted"));
                return parsed.to_string();
            }
        }
        raw.to_owned()
    })
}

// The Debug impls for the builder and the client are written by
// hand because the API key is the one secret these types hold
// (R18-A1). A derived Debug prints the full key, and logging a
// freshly built client is an ordinary, idiomatic thing for a Rust
// consumer to do, so the key prints as a redaction marker instead.
impl std::fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("proxy", &redacted_proxy_debug(&self.proxy))
            .finish()
    }
}

impl ClientBuilder {
    /// Override the API root. Useful for testing against a stub server.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Per-request timeout (default 10 seconds).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Maximum response body size in bytes (default 32 MiB). A body
    /// that grows past the cap aborts the request with a decode error
    /// naming the cap instead of being buffered whole.
    pub fn max_response_bytes(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self
    }

    /// Explicit HTTP/HTTPS proxy URL. Environment proxy variables are
    /// always ignored; only a proxy configured here is used.
    pub fn proxy(mut self, proxy: impl Into<String>) -> Self {
        self.proxy = Some(proxy.into());
        self
    }

    /// The API root currently set, as set, before the build time
    /// parsing the built client carries.
    pub fn effective_base_url(&self) -> &str {
        &self.base_url
    }

    /// The per-request timeout currently set.
    pub fn effective_timeout(&self) -> Duration {
        self.timeout
    }

    /// The maximum response body size currently set, in bytes.
    pub fn effective_max_response_bytes(&self) -> usize {
        self.max_response_bytes
    }

    /// The explicit proxy URL currently set, if any.
    pub fn effective_proxy(&self) -> Option<&str> {
        self.proxy.as_deref()
    }

    /// Build the client. Fails on an empty API key, a key that cannot be
    /// sent as an HTTP header value, a timeout of zero, a response cap
    /// of zero, an invalid proxy URL, or a base URL that does not parse,
    /// is not http or https, carries credentials, a query string or a
    /// fragment, or uses plain http for a non-loopback host. It also fails
    /// when the HTTP client itself cannot be built, which is a configuration
    /// failure on the same terms (audit A50-097).
    pub fn build(self) -> Result<Client, Error> {
        if self.api_key.trim().is_empty() {
            return Err(Error::config("API key must not be empty"));
        }
        // The key travels in the x-goog-api-key header on every request.
        // Reject values that cannot be header values here, at construction,
        // instead of letting header building drop them later (F13). The
        // built value is stored on the client, so the per request header
        // build clones it instead of revalidating the same standing
        // string on every call (audit A50-142).
        let api_key_header = HeaderValue::from_str(&self.api_key).map_err(|_| {
            Error::config("API key contains characters that cannot be sent in an HTTP header")
        })?;
        if self.timeout.is_zero() {
            return Err(Error::config("timeout must be greater than zero"));
        }
        if self.max_response_bytes == 0 {
            return Err(Error::config(
                "max_response_bytes must be greater than zero",
            ));
        }
        let base_url = parse_base_url(&self.base_url)?;
        let mut http_builder = reqwest::Client::builder()
            .timeout(self.timeout)
            .no_proxy()
            // Redirects are never followed automatically (R4-05):
            // reqwest's default policy resends the API key header to
            // whatever host a redirect names, and the Places JSON
            // endpoints do not redirect, so a redirect there surfaces
            // as an ordinary error response. The photo endpoint, which
            // does redirect, follows them manually in place_photo.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(USER_AGENT);
        if let Some(raw_proxy) = &self.proxy {
            let proxy_url = parse_proxy_url(raw_proxy)?;
            let proxy = reqwest::Proxy::all(proxy_url)
                .map_err(|e| Error::config(format!("invalid proxy configuration: {e}")))?;
            http_builder = http_builder.proxy(proxy);
        }
        let http = http_builder
            .build()
            .map_err(|e| Error::config(format!("could not build the HTTP client: {e}")))?;
        Ok(Client {
            api_key: self.api_key,
            api_key_header,
            base_url,
            http,
            max_response_bytes: self.max_response_bytes,
        })
    }
}

/// An async client for the Places API (New).
#[derive(Clone)]
pub struct Client {
    api_key: String,
    api_key_header: HeaderValue,
    base_url: String,
    http: reqwest::Client,
    max_response_bytes: usize,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("api_key", &"<redacted>")
            .field("api_key_header", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("http", &self.http)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

impl Client {
    /// A client with default settings.
    pub fn new(api_key: impl Into<String>) -> Result<Self, Error> {
        Self::builder(api_key).build()
    }

    /// Start configuring a client.
    pub fn builder(api_key: impl Into<String>) -> ClientBuilder {
        ClientBuilder {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            proxy: None,
        }
    }

    /// The API root this client was built with, in its built
    /// (parsed) form.
    pub fn effective_base_url(&self) -> &str {
        &self.base_url
    }

    /// The maximum response body size this client enforces, in
    /// bytes. The per-request timeout has no reader here because
    /// it is baked into the HTTP client at build time and the
    /// transport does not read it back. The builder's
    /// `effective_timeout` is its reader before the build. The
    /// API key has no reader anywhere, because it is the one
    /// secret these types hold.
    pub fn effective_max_response_bytes(&self) -> usize {
        self.max_response_bytes
    }

    /// Text Search: find places matching a free-form query.
    ///
    /// A `None` fields argument sends the curated default mask for
    /// this endpoint.
    pub async fn text_search(
        &self,
        request: &TextSearchRequest,
        fields: Option<&FieldMask>,
    ) -> Result<(SearchResponse, String, u16), Error> {
        let (value, body, status, _meta) =
            self.text_search_with_options(request, fields, None).await?;
        Ok((value, body, status))
    }

    /// Text Search with an explicit per-call timeout and response metadata.
    pub async fn text_search_with_options(
        &self,
        request: &TextSearchRequest,
        fields: Option<&FieldMask>,
        timeout: Option<Duration>,
    ) -> Result<(SearchResponse, String, u16, RequestMeta), Error> {
        validate_call_timeout(timeout)?;
        if request.text_query.trim().is_empty() {
            return Err(Error::config("text_query must not be empty"));
        }
        validate_min_rating(request.min_rating)?;
        validate_max_result_count(request.max_result_count)?;
        validate_page_size(request.page_size)?;
        validate_text_search_locations(request)?;
        if let Some(ev) = &request.ev_options {
            validate_ev_options(ev)?;
        }
        if let Some(origin) = request
            .routing_parameters
            .as_ref()
            .and_then(|r| r.origin.as_ref())
        {
            validate_lat_lng(origin, "routing_parameters origin")?;
        }
        let url = format!("{}/places:searchText", self.base_url);
        let mask = fields.unwrap_or_else(|| FieldMask::text_search_default());
        let mut builder = self
            .http
            .post(url)
            .headers(self.headers(Some(mask)))
            .json(request);
        if let Some(limit) = timeout {
            builder = builder.timeout(limit);
        }
        self.send_with_status_and_meta(builder).await
    }

    /// Nearby Search: find places around a location.
    ///
    /// A `None` fields argument sends the curated default mask for
    /// this endpoint.
    pub async fn nearby_search(
        &self,
        request: &NearbySearchRequest,
        fields: Option<&FieldMask>,
    ) -> Result<(SearchResponse, String, u16), Error> {
        let (value, body, status, _meta) = self
            .nearby_search_with_options(request, fields, None)
            .await?;
        Ok((value, body, status))
    }

    /// Nearby Search with an explicit per-call timeout and response metadata.
    pub async fn nearby_search_with_options(
        &self,
        request: &NearbySearchRequest,
        fields: Option<&FieldMask>,
        timeout: Option<Duration>,
    ) -> Result<(SearchResponse, String, u16, RequestMeta), Error> {
        validate_call_timeout(timeout)?;
        validate_circle(
            &request.location_restriction.circle,
            "location_restriction circle",
            true,
        )?;
        validate_max_result_count(request.max_result_count)?;
        if let Some(origin) = request
            .routing_parameters
            .as_ref()
            .and_then(|r| r.origin.as_ref())
        {
            validate_lat_lng(origin, "routing_parameters origin")?;
        }
        let url = format!("{}/places:searchNearby", self.base_url);
        let mask = fields.unwrap_or_else(|| FieldMask::nearby_search_default());
        let mut builder = self
            .http
            .post(url)
            .headers(self.headers(Some(mask)))
            .json(request);
        if let Some(limit) = timeout {
            builder = builder.timeout(limit);
        }
        self.send_with_status_and_meta(builder).await
    }

    /// Place Details for a single place id.
    ///
    /// A `None` fields argument sends the curated default mask for
    /// this endpoint.
    pub async fn place_details(
        &self,
        place_id: &str,
        fields: Option<&FieldMask>,
        language_code: Option<&str>,
        region_code: Option<&str>,
        session_token: Option<&str>,
    ) -> Result<(Place, String, u16), Error> {
        let (place, body, status, _meta) = self
            .place_details_with_options(
                place_id,
                fields,
                language_code,
                region_code,
                session_token,
                None,
            )
            .await?;
        Ok((place, body, status))
    }

    /// Place Details with an explicit per-call timeout and response metadata.
    pub async fn place_details_with_options(
        &self,
        place_id: &str,
        fields: Option<&FieldMask>,
        language_code: Option<&str>,
        region_code: Option<&str>,
        session_token: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<(Place, String, u16, RequestMeta), Error> {
        validate_call_timeout(timeout)?;
        validate_place_id(place_id)?;
        if let Some(token) = session_token {
            validate_session_token(token)?;
        }
        // The place id is a single path segment; percent encode it so an
        // unusual but valid id cannot reshape the URL (F16). Valid ids are
        // URL safe already, so this is a no-op for them.
        let url = format!("{}/places/{}", self.base_url, encode_path_segment(place_id));
        let mask = fields.unwrap_or_else(|| FieldMask::place_details_default());
        let mut builder = self.http.get(url).headers(self.headers(Some(mask)));
        if let Some(limit) = timeout {
            builder = builder.timeout(limit);
        }
        // An empty optional value means "not supplied" and is omitted,
        // not sent as an empty query parameter (R4-23, the query side
        // of the R4-17 body rule).
        let mut query: Vec<(&str, &str)> = Vec::new();
        if let Some(v) = language_code {
            if !v.is_empty() {
                query.push(("languageCode", v));
            }
        }
        if let Some(v) = region_code {
            if !v.is_empty() {
                query.push(("regionCode", v));
            }
        }
        if let Some(v) = session_token {
            query.push(("sessionToken", v));
        }
        if !query.is_empty() {
            builder = builder.query(&query);
        }
        let (place, body, status, meta): (Place, String, u16, RequestMeta) =
            self.send_with_status_and_meta(builder).await?;
        // Place Details with any sane field mask always returns an
        // identity. A success body carrying neither an id nor a
        // resource name is the wrong shape entirely, not a real place;
        // search and autocomplete empty objects stay legitimate there,
        // which is why this check lives on this endpoint only.
        if place.id.is_empty() && place.name.is_empty() {
            return Err(Error::Decode {
                detail: "place details response carried no id or name".to_owned(),
                status: Some(status),
                source: None,
            });
        }
        Ok((place, body, status, meta))
    }

    /// Autocomplete: place and query predictions for partial input.
    /// A field mask is optional for this endpoint; when given it is sent
    /// like on the other endpoints. A `None` fields argument sends no
    /// field mask header at all, unlike the search and details methods,
    /// which substitute their curated defaults. This endpoint has no
    /// curated default.
    pub async fn autocomplete(
        &self,
        request: &AutocompleteRequest,
        fields: Option<&FieldMask>,
    ) -> Result<(AutocompleteResponse, String, u16), Error> {
        let (value, body, status, _meta) = self
            .autocomplete_with_options(request, fields, None)
            .await?;
        Ok((value, body, status))
    }

    /// Autocomplete with an explicit per-call timeout and response metadata.
    pub async fn autocomplete_with_options(
        &self,
        request: &AutocompleteRequest,
        fields: Option<&FieldMask>,
        timeout: Option<Duration>,
    ) -> Result<(AutocompleteResponse, String, u16, RequestMeta), Error> {
        validate_call_timeout(timeout)?;
        if request.input.trim().is_empty() {
            return Err(Error::config("autocomplete input must not be empty"));
        }
        if let Some(token) = request.session_token.as_deref() {
            validate_session_token(token)?;
        }
        if let Some(types) = &request.included_primary_types {
            if types.len() > 1 && types.iter().any(|t| t == "(cities)" || t == "(regions)") {
                return Err(Error::config(
                    "included_primary_types may carry a collection such as (cities) or (regions) only as its sole value",
                ));
            }
        }
        if request.location_bias.is_some() && request.location_restriction.is_some() {
            return Err(Error::config(
                "location_bias and location_restriction cannot both be set",
            ));
        }
        if let Some(location) = &request.location_bias {
            validate_location_shape(
                "location_bias",
                &location.rectangle,
                &location.circle,
                false,
            )?;
        }
        if let Some(location) = &request.location_restriction {
            validate_location_shape(
                "location_restriction",
                &location.rectangle,
                &location.circle,
                true,
            )?;
        }
        if let Some(origin) = &request.origin {
            validate_lat_lng(origin, "origin")?;
        }
        let url = format!("{}/places:autocomplete", self.base_url);
        let mut builder = self
            .http
            .post(url)
            .headers(self.headers(fields))
            .json(request);
        if let Some(limit) = timeout {
            builder = builder.timeout(limit);
        }
        self.send_with_status_and_meta(builder).await
    }

    /// Download photo media for a photo resource name returned by other
    /// endpoints (for example `places/{id}/photos/{ref}`).
    pub async fn place_photo(
        &self,
        photo_name: &str,
        max_width_px: Option<u32>,
        max_height_px: Option<u32>,
        skip_http_redirect: bool,
    ) -> Result<(PhotoMedia, Option<String>, u16), Error> {
        let (media, body, status, _meta) = self
            .place_photo_with_options(
                photo_name,
                max_width_px,
                max_height_px,
                skip_http_redirect,
                None,
            )
            .await?;
        Ok((media, body, status))
    }

    /// Download photo media with an explicit per-call timeout and response metadata.
    pub async fn place_photo_with_options(
        &self,
        photo_name: &str,
        max_width_px: Option<u32>,
        max_height_px: Option<u32>,
        skip_http_redirect: bool,
        timeout: Option<Duration>,
    ) -> Result<(PhotoMedia, Option<String>, u16, RequestMeta), Error> {
        validate_call_timeout(timeout)?;
        validate_photo_params(photo_name, max_width_px, max_height_px)?;
        let started = std::time::Instant::now();
        // The photo name is structural (places/{id}/photos/{ref}). Its
        // segments are validated strictly, and each segment is percent
        // encoded as it is interpolated, so no segment can reshape the
        // path or smuggle in query parameters. This endpoint carries
        // the API key as a query parameter, which is why path escapes
        // here are credential relevant.
        let url = format!("{}/{}/media", self.base_url, encode_photo_name(photo_name));
        let mut query: Vec<(&str, String)> = vec![("key", self.api_key.clone())];
        if let Some(w) = max_width_px {
            query.push(("maxWidthPx", w.to_string()));
        }
        if let Some(h) = max_height_px {
            query.push(("maxHeightPx", h.to_string()));
        }
        if skip_http_redirect {
            query.push(("skipHttpRedirect", "true".to_owned()));
        }
        let response = self.fetch_photo(&url, &query, timeout).await?;
        let status = response.status();
        let content_type = content_type_of(&response);
        let retry_after = retry_after_of(&response);
        let request_id = request_id_of(response.headers());
        if !status.is_success() {
            // The host that finally answered, after any redirects.
            // When it is not the API host, failures belong to the
            // image host. The value is read only on this path, so
            // it is computed here rather than on every photo call
            // (audit A50-040).
            let final_host = response.url().host_str().map(str::to_owned);
            let mut err = read_error_body(response, status.as_u16(), true)
                .await
                .with_retry_after(retry_after)
                .with_request_id(request_id);
            let mut notes: Vec<String> = Vec::new();
            let base_host = reqwest::Url::parse(&self.base_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned));
            if let (Some(final_host), Some(base_host)) = (&final_host, &base_host) {
                if final_host != base_host {
                    notes.push(format!(
                        "the failure came from the image host {final_host} after a redirect, not from the Places API"
                    ));
                }
            }
            if let Some(ct) = &content_type {
                notes.push(format!("content type {ct}"));
            }
            if !notes.is_empty() {
                err = err.with_note(&notes.join("; "));
            }
            return Err(err);
        }
        if skip_http_redirect {
            let body = self.read_success_text(response, status, true).await?;
            if let Some(err) = envelope_error(status.as_u16(), &body, retry_after) {
                return Err(err.with_request_id(request_id));
            }
            let media: PhotoMediaJson = decode_typed(&body, status.as_u16())?;
            // The same identity guard Place Details carries (R4-06):
            // a success body with neither a name nor a URI is the
            // wrong shape entirely, not a photo result pointing at an
            // empty URI.
            if media.name.is_empty() && media.photo_uri.is_empty() {
                return Err(Error::Decode {
                    detail: "photo media response carried no name or photo uri".to_owned(),
                    status: Some(status.as_u16()),
                    source: None,
                });
            }
            let meta = RequestMeta {
                status_code: Some(status.as_u16()),
                request_id,
                latency_ms: started.elapsed().as_secs_f64() * 1000.0,
            };
            return Ok((PhotoMedia::Uri(media), Some(body), status.as_u16(), meta));
        }
        // The body is read and checked for an error envelope before
        // any content type reasoning. Real error responses carry
        // application/json, so gating on the declared type first
        // would throw the envelope's status and message away; only a
        // body that is not an envelope goes on to the declared type
        // gate and the magic bytes check that judge an image claim.
        let bytes = self
            .read_capped_body(response, status, "photo body", true)
            .await?;
        if let Ok(text) = std::str::from_utf8(&bytes) {
            if let Some(err) = envelope_error(status.as_u16(), text, retry_after) {
                return Err(err.with_request_id(request_id));
            }
        }
        // A photo body must declare an image content type (R4-06).
        // Accepting bytes with no declared type let a redirect target
        // serve anything at all (an HTML error page, a metadata
        // response) and have it handed back as a photo. The folded
        // media type is computed once here and shared by both
        // judges below (audit A50-040).
        let media_type = content_type.as_deref().map(media_type_of);
        match &content_type {
            Some(_) if media_type.as_deref().is_some_and(declares_image) => {}
            Some(ct) => {
                return Err(Error::Decode {
                    detail: format!("photo endpoint returned a non-image content type: {ct}"),
                    status: Some(status.as_u16()),
                    source: None,
                });
            }
            None => {
                return Err(Error::Decode {
                    detail: "photo endpoint returned no content type; refusing to treat the body as an image".to_owned(),
                    status: Some(status.as_u16()),
                    source: None,
                });
            }
        }
        validate_photo_magic(&bytes, media_type.as_deref(), status.as_u16())?;
        let meta = RequestMeta {
            status_code: Some(status.as_u16()),
            request_id,
            latency_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        Ok((
            PhotoMedia::Bytes(PhotoResponse {
                bytes,
                content_type,
            }),
            None,
            status.as_u16(),
            meta,
        ))
    }

    async fn fetch_photo(
        &self,
        url: &str,
        query: &[(&str, String)],
        timeout: Option<Duration>,
    ) -> Result<reqwest::Response, Error> {
        let mut current = reqwest::Url::parse(url)
            .map_err(|e| Error::config(format!("invalid photo request URL: {e}")))?;
        {
            let mut pairs = current.query_pairs_mut();
            for (name, value) in query {
                pairs.append_pair(name, value);
            }
        }
        // The first request URL carries the configured base's scheme
        // and host; each hop is screened against that trust, so the
        // origin stays beside the loop.
        let origin = current.clone();
        let mut hops = 0;
        loop {
            let mut req = self.http.get(current.clone());
            if let Some(limit) = timeout {
                req = req.timeout(limit);
            }
            let response = req.send().await.map_err(Error::network_redacted)?;
            if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Ok(response);
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let Some(location) = location else {
                // A redirect status with nowhere to go is the final
                // response; the caller's status handling judges it.
                return Ok(response);
            };
            hops += 1;
            if hops > MAX_PHOTO_REDIRECTS {
                return Err(Error::network_detail(format!(
                    "redirect: too many redirects (over {MAX_PHOTO_REDIRECTS}) following the photo resource"
                )));
            }
            current = current.join(&location).map_err(|e| {
                Error::network_detail(format!(
                    "redirect: the photo endpoint sent an invalid redirect location: {e}"
                ))
            })?;
            screen_redirect_target(&origin, &current)?;
        }
    }

    /// Read a success response body as text under the size cap, for
    /// the JSON endpoints and the JSON form of the photo endpoint.
    /// Failures keep the HTTP status. `redact` is the photo path
    /// reading, passed through to the body reader (audit A50-098).
    async fn read_success_text(
        &self,
        response: reqwest::Response,
        status: reqwest::StatusCode,
        redact: bool,
    ) -> Result<String, Error> {
        let bytes = self
            .read_capped_body(response, status, "response body", redact)
            .await?;
        String::from_utf8(bytes).map_err(|e| Error::Decode {
            detail: format!("response body was not valid UTF-8: {e}"),
            status: Some(status.as_u16()),
            source: Some(Box::new(e)),
        })
    }

    /// Read a success response body under the size cap, mapping the
    /// outcome onto the errors every endpoint shares. Over the cap is
    /// a decode error naming the cap; a failed read is a decode error
    /// that keeps the HTTP status as data (R4-10: the failure used to
    /// be classified Network, whose contract is that no response was
    /// produced, and the status survived only as message prose). The
    /// one carve out is a timeout (Round 25 landing repair): a
    /// deadline that fires while a success body is still streaming
    /// is the caller's own timeout, not a body that failed to
    /// decode, so it surfaces as the timeout network error the
    /// error body read produces, on this path too.
    /// `label` names the body in the cap message: "response body" on
    /// the JSON paths, "photo body" on the photo bytes path, whose
    /// wording predates this shared helper.
    async fn read_capped_body(
        &self,
        response: reqwest::Response,
        status: reqwest::StatusCode,
        label: &str,
        redact: bool,
    ) -> Result<Vec<u8>, Error> {
        // The two gzip predicates are the only header reads this
        // path makes, so they are judged before the response is
        // consumed instead of cloning the whole header map for
        // them (audit A50-039).
        let names_gzip = content_encoding_names_gzip(response.headers());
        let transport_decoded = transport_decoded_gzip(response.headers());
        match stream_body_capped(response, self.max_response_bytes).await {
            BodyRead::Complete(bytes) => {
                // A gzip body the transport did not decode (its
                // Content-Encoding matching reads the first
                // header value and honours only its exact
                // lowercase token form) is decoded here, once,
                // under the same cap (Round 31, Decoder Minor
                // F4). The guard is the shared three part
                // condition (`gzip_step`): the magic bytes, a
                // header naming gzip
                // (`content_encoding_names_gzip`), and the
                // transport not having decoded the body already
                // (`transport_decoded_gzip`). The decode itself
                // is one capped pass (`gunzip_capped`).
                match gzip_step(
                    &bytes,
                    names_gzip,
                    transport_decoded,
                    self.max_response_bytes,
                ) {
                    Some(Gunzip::Done(out)) => Ok(out),
                    Some(Gunzip::OverCap(_)) => Err(Error::Decode {
                        detail: format!(
                            "{label} exceeded the maximum of {} bytes",
                            self.max_response_bytes
                        ),
                        status: Some(status.as_u16()),
                        source: None,
                    }),
                    Some(Gunzip::Failed { error, .. }) => Err(Error::Decode {
                        detail: format!(
                            "{label} carried a gzip body that failed to decompress: {error}"
                        ),
                        status: Some(status.as_u16()),
                        source: Some(Box::new(error)),
                    }),
                    None => Ok(bytes),
                }
            }
            BodyRead::TooLarge => Err(Error::Decode {
                detail: format!(
                    "{label} exceeded the maximum of {} bytes",
                    self.max_response_bytes
                ),
                status: Some(status.as_u16()),
                source: None,
            }),
            BodyRead::Failed(read_error) => {
                if read_error.is_timeout() {
                    return Err(Error::network_body_read_timeout_labelled(label));
                }
                // On the photo path the read error is recorded as
                // its transport class token only, with no source
                // kept. A rendered transport error can embed the
                // request URL, and the photo URL carries the API
                // key (R4-07, audit A50-098). On the JSON paths
                // the rendered error is recorded and the cause is
                // kept as the typed source, as the sibling UTF-8
                // seat does (audit A50-100).
                if redact {
                    return Err(Error::Decode {
                        detail: format!(
                            "HTTP {} received, body read failed: {}: transport error",
                            status.as_u16(),
                            transport_class(&read_error)
                        ),
                        status: Some(status.as_u16()),
                        source: None,
                    });
                }
                Err(Error::Decode {
                    detail: format!(
                        "HTTP {} received, body read failed: {read_error}",
                        status.as_u16()
                    ),
                    status: Some(status.as_u16()),
                    source: Some(Box::new(read_error)),
                })
            }
        }
    }

    /// Headers shared by every request: the API key, and the field mask
    /// when the endpoint uses one. Both header values are built before
    /// the request path (the key's at build time, the mask's at its
    /// construction, audit A50-212), so this seat only clones them.
    fn headers(&self, mask: Option<&FieldMask>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(API_KEY_HEADER, self.api_key_header.clone());
        if let Some(mask) = mask {
            headers.insert(FIELD_MASK_HEADER, mask.header_send_value().clone());
        }
        headers
    }

    /// Send a JSON request and decode the success body, keeping the
    /// response body text and the HTTP status alongside the value.
    /// The body rides along so the Python layer can build its raw
    /// view from the wire payload itself instead of from a
    /// reserialization of the typed value (Round 16), and the status
    /// rides along so a Python side conversion failure can carry it.
    /// Every failure keeps both facts it knows, the HTTP status and,
    /// for body read failures, the read error itself. Neither is
    /// silently dropped.
    async fn send_with_status_and_meta<T: DeserializeOwned>(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Result<(T, String, u16, RequestMeta), Error> {
        let started = std::time::Instant::now();
        let response = builder.send().await.map_err(Error::network)?;
        let status = response.status();
        let retry_after = retry_after_of(&response);
        let request_id = request_id_of(response.headers());
        if !status.is_success() {
            return Err(read_error_body(response, status.as_u16(), false)
                .await
                .with_retry_after(retry_after)
                .with_request_id(request_id));
        }
        let body = self.read_success_text(response, status, false).await?;
        // An error envelope on a success status is an error, exactly
        // as if it had arrived on its own HTTP code.
        if let Some(err) = envelope_error(status.as_u16(), &body, retry_after) {
            return Err(err.with_request_id(request_id));
        }
        let value = decode_typed::<T>(&body, status.as_u16())?;
        let meta = RequestMeta {
            status_code: Some(status.as_u16()),
            request_id,
            latency_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        Ok((value, body, status.as_u16(), meta))
    }
}

/// Decode a typed response value from a success body, naming the
/// field path of a decode failure in the error detail (Round 23).
/// The bare serde message names the expected type and a line and
/// column, but not which documented field carried the wrong type,
/// so a core refusal (audit finding M2) was the one decode failure a
/// caller could not locate from the message; the Python layer's own
/// refusals name the payload key they failed on. The path runs from
/// the response root in wire names (`places[1].rating`), including
/// the element index for a list member, and a failure at the root
/// itself keeps the bare serde message. The HTTP status rides along
/// exactly as it did through the plain decode.
///
/// Round 24: the root failure renders its path through
/// serde_path_to_error as a bare `?` placeholder (a root segment
/// whose key serde cannot name), which the Python layer then quoted
/// as if it were a field name. A path of `.` or `?` is the root and
/// keeps the bare message, and a trailing `.?` segment (a failure
/// naming a container's unnamed member) trims to the parent path
/// that is known.
///
/// Round 29: a large body whose bracket nesting trips the parser
/// recursion limit is refused from the structural walk instead of
/// from the parse. Every model in the decode graph flattens its
/// unknown fields into an extra map rather than skipping them, so
/// a body that deep fails the parse with the recursion limit
/// wherever the deep value sits, and the walk names the same
/// failure (the same path, the same line and column) at the scan's
/// own per byte rate. Running the parse anyway bought nothing but
/// its failure unwind, which the round measured at roughly the
/// open frame count times the bytes before the failure point. The
/// refusal carries no source error, since no parse ran. The
/// preflight is gated (see `preflight_trip` in the errors
/// module): past the shared size bound the walk runs only when
/// the body's bracket census reaches the depth limit, so a large
/// body of few brackets parses exactly as it did before the
/// preflight existed.
fn decode_typed<T: DeserializeOwned>(body: &str, status: u16) -> Result<T, Error> {
    let root_is_object = body
        .bytes()
        .find(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        == Some(b'{');
    if root_is_object {
        if let Some(trip) = crate::errors::preflight_trip(body) {
            let inner = trip.message(body);
            let detail = if trip.path.is_empty() {
                inner
            } else {
                format!("{}: {inner}", trip.path)
            };
            return Err(Error::Decode {
                detail,
                status: Some(status),
                source: None,
            });
        }
    }
    let mut deserializer = serde_json::Deserializer::from_str(body);
    serde_path_to_error::deserialize(&mut deserializer).map_err(|e| {
        let path = e.path().to_string();
        let inner = e.into_inner();
        let detail = if path == "." || path == "?" {
            inner.to_string()
        } else if let Some(parent) = path.strip_suffix(".?") {
            format!("{parent}: {inner}")
        } else {
            format!("{path}: {inner}")
        };
        Error::Decode {
            detail,
            status: Some(status),
            source: Some(Box::new(inner)),
        }
    })
}

/// Outcome of reading a response body under a size cap. A failed
/// read keeps the transport error itself rather than its text, so
/// the caller can still tell a timeout from any other failure
/// (Round 25 landing repair).
enum BodyRead {
    Complete(Vec<u8>),
    TooLarge,
    Failed(reqwest::Error),
}

/// The reserve both body readers size their buffer by: the
/// announced body length, bounded by the reader's own cap
/// (audit A50-162).
fn reserve_for(response: &reqwest::Response, cap: usize) -> usize {
    response
        .content_length()
        .map_or(0, |n| (n as usize).min(cap))
}

/// The gzip step both body readers share (audit A50-065): a
/// body the transport did not decode is decoded here, once,
/// under the reader's cap, when the three part guard holds:
/// the magic bytes, a header naming gzip, and the transport
/// not having decoded the body already. Returns None when
/// the guard fails and the body stands as read.
fn gzip_step(
    bytes: &[u8],
    names_gzip: bool,
    transport_decoded: bool,
    cap: usize,
) -> Option<Gunzip> {
    if bytes.starts_with(&GZIP_MAGIC) && names_gzip && !transport_decoded {
        Some(gunzip_capped(bytes, cap))
    } else {
        None
    }
}

/// Read a body as a stream, aborting as soon as it grows past `cap`
/// instead of buffering it whole.
async fn stream_body_capped(response: reqwest::Response, cap: usize) -> BodyRead {
    use futures_util::StreamExt;
    // Reserve the announced body size, bounded by the cap so a
    // hostile content length cannot force an allocation past what
    // the cap already permits as real bytes, instead of growing
    // from zero and copying on every reallocation (audit A50-146).
    // The reservation is fallible: a claim near a caller set cap
    // can exceed what this process can allocate, or overflow the
    // capacity arithmetic when the cap itself is huge, and
    // neither may fail the read before a byte arrives. A failed
    // reservation leaves the buffer to grow as bytes come in,
    // and the cap checks below judge the bytes that arrive.
    let reserve = reserve_for(&response, cap);
    let mut stream = response.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    let _ = buf.try_reserve(reserve);
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(chunk) => {
                if buf.len() + chunk.len() > cap {
                    return BodyRead::TooLarge;
                }
                buf.extend_from_slice(&chunk);
            }
            Err(e) => return BodyRead::Failed(e),
        }
    }
    BodyRead::Complete(buf)
}

/// Read an error response body and build the error from it. The read
/// is capped and truncation is harmless (messages are capped again
/// downstream), and the error records that the read was capped when
/// it was, so the capped length is never reported as the body size.
/// A read failure discards the partial body, which is
/// unreliable by definition, and keeps the HTTP fallback class with
/// the read failure recorded in the message, so neither the status
/// nor the read error is lost. `redact` is set on the photo path,
/// whose request URL carries the API key. A read failure there is
/// recorded as its transport class token only, never as a rendered
/// transport error, which can embed the URL (R4-07, audit A50-098).
async fn read_error_body(response: reqwest::Response, status: u16, redact: bool) -> Error {
    // The two gzip predicates are the only header reads this
    // path makes, so they are judged before the response is
    // consumed instead of cloning the whole header map for
    // them (audit A50-039).
    let names_gzip = content_encoding_names_gzip(response.headers());
    let transport_decoded = transport_decoded_gzip(response.headers());
    let (buf, capped) = match read_error_stream(response, status, redact).await {
        Ok(pair) => pair,
        Err(error) => return error,
    };
    finish_error_body(buf, capped, names_gzip, transport_decoded, status)
}

/// The streaming read half of the error body path (audit
/// A50-080), split from the construction so each half reads
/// on its own: the read to the error cap, with the one probe
/// past an exactly full cap, returning the bytes and the
/// capped flag, or one of the read's three early errors (a
/// streaming timeout, an unreadable read, a timeout past
/// the cap) in the order it occurs.
async fn read_error_stream(
    response: reqwest::Response,
    status: u16,
    redact: bool,
) -> Result<(Vec<u8>, bool), Error> {
    use futures_util::StreamExt;
    // The same reservation as the success reader, bounded by this
    // path's own cap (audit A50-146).
    let reserve = reserve_for(&response, ERROR_BODY_CAP);
    let mut stream = response.bytes_stream();
    let mut buf = Vec::with_capacity(reserve);
    let mut capped = false;
    while buf.len() < ERROR_BODY_CAP {
        match stream.next().await {
            Some(Ok(chunk)) => {
                let take = (ERROR_BODY_CAP - buf.len()).min(chunk.len());
                if take < chunk.len() {
                    capped = true;
                }
                buf.extend_from_slice(&chunk[..take]);
            }
            Some(Err(e)) => {
                // A timeout that fires while the error body is
                // still streaming is the caller's own deadline,
                // not a corrupt or truncated body (Round 25, red
                // team Minor 1): it surfaces as the timeout
                // network error it is, so the timeout token and
                // the retryable reading survive instead of a bare
                // HTTP class with an unreadable body note.
                if e.is_timeout() {
                    return Err(Error::network_body_read_timeout());
                }
                return Err(unreadable_body_error(status, &e, redact));
            }
            None => break,
        }
    }
    if buf.len() == ERROR_BODY_CAP && !capped {
        // The read filled the cap exactly at a chunk boundary, so
        // whether the body ended there or kept going is only known
        // by asking the stream for more (Round 23). An over cap body
        // used to be reported with the capped read length as if it
        // were the body size; the probe keeps the two apart. A read
        // failure past the cap does not change the classification:
        // the capped prefix is already in hand and the body had not
        // ended, so it counts as capped. The one exception is a
        // timeout (Round 25 landing repair): a stream error past
        // the cap must not be read as proof of capping when the
        // caller's own deadline is what fired, or the timeout
        // token is lost in exactly the corner this probe exists
        // for.
        loop {
            match stream.next().await {
                Some(Ok(chunk)) if chunk.is_empty() => continue,
                Some(Ok(_)) => {
                    capped = true;
                    break;
                }
                Some(Err(e)) => {
                    if e.is_timeout() {
                        return Err(Error::network_body_read_timeout());
                    }
                    capped = true;
                    break;
                }
                None => break,
            }
        }
    }
    Ok((buf, capped))
}

/// Build the error from the error body's read (audit
/// A50-080): the gzip step, then the construction choice
/// between the capped and the detailed reading.
fn finish_error_body(
    buf: Vec<u8>,
    capped: bool,
    names_gzip: bool,
    transport_decoded: bool,
    status: u16,
) -> Error {
    // A gzip body the transport did not decode is decoded
    // here before the envelope is read (Round 31, Decoder
    // Minor F4), through the shared step (`gzip_step`) the
    // success path also applies: the magic bytes, a header
    // naming gzip (`content_encoding_names_gzip`), and the
    // transport not having decoded the body already
    // (`transport_decoded_gzip`). The decode itself is one
    // capped pass (`gunzip_capped`). The cap
    // judges the decompressed form, as it does on the
    // transport decoded path: a form that runs past it is
    // read as capped. A stream that fails is judged by what
    // the raw read itself did. When the raw read stopped at
    // the cap, the stream in hand is a truncated prefix of a
    // longer body and its failure is the cut, so the
    // decompressed prefix it yielded is read as the capped
    // prefix it is, and a stream that yielded nothing leaves
    // the raw capped bytes to the capped reading below. When
    // the whole compressed body arrived, the stream is
    // corrupt inside it, and claiming the read stopped at
    // the cap would be untrue (Round 41, Finding 5): the
    // body is reported unreadable instead, the same
    // construction the transport route gives the same body
    // under the exact lowercase declaration its own decoder
    // refuses.
    let gunzipped = match gzip_step(&buf, names_gzip, transport_decoded, ERROR_BODY_CAP) {
        Some(Gunzip::Done(out)) => Some((out, capped)),
        Some(Gunzip::OverCap(out)) => Some((out, true)),
        Some(Gunzip::Failed { partial, error }) => {
            if !capped {
                // A decompression failure carries no URL, so
                // its rendering is safe on the photo path too
                // and needs no redaction (audit A50-098).
                return Error::from_unreadable_body(status, &error.to_string());
            }
            if partial.is_empty() {
                None
            } else {
                Some((partial, true))
            }
        }
        None => None,
    };
    let (buf, capped) = match gunzipped {
        Some(pair) => pair,
        None => (buf, capped),
    };
    let text = String::from_utf8_lossy(&buf);
    if capped {
        Error::from_capped_error_body(status, &text, ERROR_BODY_CAP)
    } else {
        Error::from_response_detailed(status, &text)
    }
}

/// The unreadable body error for a failed error body read. Under
/// `redact` (the photo path) the read error enters the text only
/// as its transport class token, in the shape `network_redacted`
/// uses, because a rendered transport error can embed the request
/// URL and the photo URL carries the API key (R4-07, audit
/// A50-098). On the JSON paths the rendered error is recorded as
/// it always was.
fn unreadable_body_error(status: u16, read_error: &reqwest::Error, redact: bool) -> Error {
    if redact {
        Error::from_unreadable_body(
            status,
            &format!("{}: transport error", transport_class(read_error)),
        )
    } else {
        Error::from_unreadable_body(status, &read_error.to_string())
    }
}

/// The first two bytes of a gzip stream.
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

/// Whether any `Content-Encoding` header value names gzip
/// among its comma separated tokens, case insensitively.
/// Content coding tokens are case insensitive and the header
/// is a list, so `GZip` and `gzip, identity` and
/// `identity, gzip` all name the one encoding this client
/// decodes (Round 31, Decoder Minor F4).
fn content_encoding_names_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(reqwest::header::CONTENT_ENCODING)
        .iter()
        .any(|value| {
            value.to_str().is_ok_and(|text| {
                text.split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("gzip"))
            })
        })
}

/// Whether the transport already decoded this response's gzip
/// body. The transport keys its own decision on the first
/// `Content-Encoding` value it is given, and it claims the
/// body only when that value is exactly the lowercase token,
/// the whole value with nothing beside it: the case variant
/// spellings and the list forms all reach this layer still
/// compressed, which is the gap the core side decoding fills.
/// This judgement rests on the first value alone, matching
/// that keying (Round 31 landing repair), and it compares
/// the value trimmed of surrounding whitespace against the
/// lowercase token, one step wider than the transport's own
/// test. The wider step can only move a body toward not
/// decoding twice, and no wire input reaches it, because
/// header values arrive stripped of surrounding whitespace
/// from the wire parser. Reading any later
/// value as the transport's claim would leave a body it never
/// touched compressed in the duplicate arrangement where a
/// case variant stands first and the exact token second. A
/// body the transport claimed is never decoded a second time
/// here. That matters for a twice compressed body declared
/// once: the transport peels its one layer, the remaining
/// layer still carries the gzip magic, and its standing
/// behaviour (the inner body is not an envelope this client
/// reads) is kept because the exact token says the transport
/// already did its pass.
fn transport_decoded_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(reqwest::header::CONTENT_ENCODING)
        .iter()
        .next()
        .is_some_and(|value| value.to_str().is_ok_and(|text| text.trim() == "gzip"))
}

/// The outcome of one capped gzip decompression pass.
enum Gunzip {
    /// The stream decoded whole.
    Done(Vec<u8>),
    /// The decompressed form ran past the cap; the bytes are
    /// its prefix at the cap.
    OverCap(Vec<u8>),
    /// The stream failed. Output produced before the failure
    /// rides along, because a stream cut short by a read cap
    /// yields its prefix before it reports the cut. The error
    /// itself rides along typed, so a caller can keep it as a
    /// source instead of only its rendering (audit A50-100).
    Failed {
        partial: Vec<u8>,
        error: std::io::Error,
    },
}

/// Decompress one gzip body under an output cap. Exactly one
/// pass is ever made: a body that decodes to a further gzip
/// stream keeps it, which is what twice compressed bodies
/// declared once meet on this path as on the transport path.
fn gunzip_capped(bytes: &[u8], cap: usize) -> Gunzip {
    use std::io::Read;
    let mut decoder = flate2::read::GzDecoder::new(bytes);
    let mut out = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match decoder.read(&mut chunk) {
            Ok(0) => return Gunzip::Done(out),
            Ok(read) => {
                out.extend_from_slice(&chunk[..read]);
                if out.len() > cap {
                    out.truncate(cap);
                    return Gunzip::OverCap(out);
                }
            }
            Err(error) => {
                return Gunzip::Failed {
                    partial: out,
                    error,
                };
            }
        }
    }
}

/// The mapped error for a success response whose body is actually a
/// Google error envelope, with the response's `Retry-After` attached,
/// or `None` when the body carries no envelope. Shared by the JSON
/// paths and both photo branches so the check and the error
/// construction cannot drift apart. The envelope is parsed once for
/// both (Round 29, Finding 1).
fn envelope_error(status: u16, body: &str, retry_after: Option<f64>) -> Option<Error> {
    Error::from_success_body(status, body).map(|err| err.with_retry_after(retry_after))
}

/// The `Retry-After` header in seconds, when present. Both forms
/// are read (R4-25): delta seconds, and the HTTP date form, where a
/// date in the past yields zero (retry now). Fractional delta
/// values keep their fraction (Round 24, the declared Python type
/// is `float`); a negative or non-finite delta and an unparseable
/// value are left unread.
fn retry_after_of(response: &reqwest::Response) -> Option<f64> {
    let raw = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?;
    parse_retry_after(raw, std::time::SystemTime::now())
}

fn parse_retry_after(raw: &str, now: std::time::SystemTime) -> Option<f64> {
    let raw = raw.trim();
    // The delta form is a plain decimal, digits with an optional
    // single fractional part (audit A50-004). The float parser
    // also admits the exponent, sign and bare point forms, none
    // of which the HTTP grammar allows, so the shape is judged
    // before the value is read. Fractional values keep their
    // fraction (Round 24).
    let plain_decimal = {
        let mut parts = raw.splitn(2, '.');
        let whole = parts.next().unwrap_or("");
        let fraction = parts.next();
        !whole.is_empty()
            && whole.bytes().all(|b| b.is_ascii_digit())
            && match fraction {
                None => true,
                Some(f) => !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()),
            }
    };
    if plain_decimal {
        if let Ok(seconds) = raw.parse::<f64>() {
            return if seconds.is_finite() && seconds >= 0.0 {
                Some(seconds)
            } else {
                None
            };
        }
    }
    let when = httpdate::parse_http_date(raw).ok()?;
    match when.duration_since(now) {
        Ok(duration) => Some(duration.as_secs_f64()),
        Err(_) => Some(0.0),
    }
}

fn content_type_of(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

fn request_id_of(headers: &HeaderMap) -> Option<String> {
    for name in ["x-goog-request-id", "x-guploader-uploadid", "x-request-id"] {
        if let Some(raw) = headers.get(name).and_then(|v| v.to_str().ok()) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn validate_call_timeout(timeout: Option<Duration>) -> Result<(), Error> {
    if let Some(t) = timeout {
        if t.is_zero() {
            return Err(Error::config("timeout must be greater than zero"));
        }
    }
    Ok(())
}

fn parse_proxy_url(raw: &str) -> Result<reqwest::Url, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw || raw.chars().any(char::is_control) {
        return Err(Error::config(
            "proxy URL must be a non-empty URL without surrounding whitespace or control characters",
        ));
    }
    let parsed =
        reqwest::Url::parse(raw).map_err(|e| Error::config(format!("invalid proxy URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Error::config(format!(
            "proxy scheme must be http or https, got {:?}",
            parsed.scheme()
        )));
    }
    if parsed.host_str().is_none() || parsed.fragment().is_some() {
        return Err(Error::config(
            "proxy URL must include a host and must not carry a fragment",
        ));
    }
    Ok(parsed)
}

// The redirect and base URL screening family lives in its
// own module (audit A50-160); the names the client reads
// are re-exported here so their paths do not move. The
// name only this module's tests read rides a second, test
// gated re-export (audit A50-217), so no block needs an
// unused import allow.
#[cfg(test)]
pub(crate) use crate::screening::ipv6_embedded_ipv4;
pub(crate) use crate::screening::{parse_base_url, screen_redirect_target};

fn validate_place_id(place_id: &str) -> Result<(), Error> {
    if place_id.trim().is_empty()
        || place_id.contains('/')
        || place_id.contains(char::is_whitespace)
        || place_id == "."
        || place_id == ".."
        || place_id
            .chars()
            .any(|c| matches!(c, '?' | '#' | '%' | '\\') || c.is_control())
    {
        return Err(Error::config(format!("invalid place id: {place_id:?}")));
    }
    Ok(())
}

fn validate_circle_radius(radius: f64) -> Result<(), Error> {
    if !(radius > 0.0 && radius <= 50_000.0) {
        return Err(Error::config(format!(
            "circle radius must be in (0, 50000] meters, got {radius}"
        )));
    }
    Ok(())
}

/// A bias circle may touch either bound, unlike a restriction circle.
fn validate_bias_circle_radius(radius: f64) -> Result<(), Error> {
    if !(0.0..=50_000.0).contains(&radius) {
        return Err(Error::config(format!(
            "bias circle radius must be in [0, 50000] meters, got {radius}"
        )));
    }
    Ok(())
}

fn validate_min_rating(min_rating: Option<f64>) -> Result<(), Error> {
    if let Some(rating) = min_rating {
        // Documented range 0 to 5 at a 0.5 cadence; the API rounds up to
        // the nearest 0.5, so only the range is enforced here.
        if !(0.0..=5.0).contains(&rating) {
            return Err(Error::config(format!(
                "min_rating must be between 0 and 5, got {rating}"
            )));
        }
    }
    Ok(())
}

/// The count range both count validators share, 1 to 20,
/// rendered under each validator's own field name.
fn validate_count(value: Option<u32>, name: &str) -> Result<(), Error> {
    if let Some(count) = value {
        if !(1..=20).contains(&count) {
            return Err(Error::config(format!(
                "{name} must be between 1 and 20, got {count}"
            )));
        }
    }
    Ok(())
}

fn validate_max_result_count(max_result_count: Option<u32>) -> Result<(), Error> {
    validate_count(max_result_count, "max_result_count")
}

fn validate_page_size(page_size: Option<u32>) -> Result<(), Error> {
    validate_count(page_size, "page_size")
}

/// Session tokens must be URL and filename safe base64 strings of at most
/// 36 ASCII characters; anything else earns an INVALID_ARGUMENT from the
/// API, so it is rejected locally instead (F14).
fn validate_session_token(token: &str) -> Result<(), Error> {
    let valid = !token.is_empty()
        && token.len() <= 36
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid {
        return Err(Error::config(format!(
            "invalid session token: {token:?} (expected URL safe base64, at most 36 characters)"
        )));
    }
    Ok(())
}

fn validate_text_search_locations(request: &TextSearchRequest) -> Result<(), Error> {
    if request.location_bias.is_some() && request.location_restriction.is_some() {
        return Err(Error::config(
            "location_bias and location_restriction cannot both be set",
        ));
    }
    if let Some(bias) = &request.location_bias {
        validate_location_shape("location_bias", &bias.rectangle, &bias.circle, false)?;
    }
    if let Some(restriction) = &request.location_restriction {
        validate_viewport(&restriction.rectangle, "location_restriction rectangle")?;
    }
    Ok(())
}

/// Validate one coordinate component against its range,
/// rendering the refusal both components share.
fn validate_coordinate(
    coordinate: &WireFloat,
    label: &str,
    name: &str,
    low: f64,
    high: f64,
) -> Result<(), Error> {
    let value = coordinate.value();
    if coordinate.is_null()
        || coordinate.is_absent()
        || !value.is_finite()
        || !(low..=high).contains(&value)
    {
        return Err(Error::config(format!(
            "{label} {name} must be finite and within {low} to {high}, got {}",
            if coordinate.is_null() {
                "null".to_owned()
            } else if coordinate.is_absent() {
                "a missing value".to_owned()
            } else {
                value.to_string()
            }
        )));
    }
    Ok(())
}

/// Coordinates are validated in the core, where requests are
/// assembled, not only in the Python layer (R4-03): a non-finite
/// coordinate serializes as JSON null and an out-of-range one passes
/// to the wire unchanged, so both are local errors here. Latitude
/// must be finite and within -90 to 90, longitude finite and within
/// -180 to 180, exactly the ranges the API documents.
fn validate_lat_lng(point: &LatLng, label: &str) -> Result<(), Error> {
    // A coordinate the wire carried as an explicit null reads as
    // the typed default internally (Round 16), but on a request it
    // is still the non-finite shape this validation exists to
    // reject, since it would serialize back out as JSON null. A
    // coordinate that is absent altogether (a state the wrapper
    // carries separately since Round 23) is refused on the same
    // ground: its internal reading is 0.0, and sending the request
    // would aim it at that coordinate without a word.
    validate_coordinate(&point.latitude, label, "latitude", -90.0, 90.0)?;
    validate_coordinate(&point.longitude, label, "longitude", -180.0, 180.0)
}

fn validate_viewport(viewport: &Viewport, label: &str) -> Result<(), Error> {
    validate_lat_lng(&viewport.low, &format!("{label} low"))?;
    validate_lat_lng(&viewport.high, &format!("{label} high"))
}

/// Validate a circle's center and radius. Restriction circles use the
/// strict radius rule (greater than 0, at most 50000; the zero radius
/// autocomplete restriction of R4-21 fails here); bias circles may
/// touch either bound, the rule the API documents for a bias.
fn validate_circle(circle: &Circle, label: &str, restriction: bool) -> Result<(), Error> {
    validate_lat_lng(&circle.center, &format!("{label} center"))?;
    if restriction {
        validate_circle_radius(circle.radius)
    } else {
        validate_bias_circle_radius(circle.radius)
    }
}

/// EV option values are caller supplied floats; a non-finite one
/// serializes as JSON null (R4-03), so it is rejected locally.
fn validate_ev_options(ev: &EvOptions) -> Result<(), Error> {
    if let Some(rate) = ev.minimum_charging_rate_kw {
        if !rate.is_finite() {
            return Err(Error::config(format!(
                "ev_options minimum_charging_rate_kw must be finite, got {rate}"
            )));
        }
    }
    Ok(())
}

/// One location value carries exactly one shape: a rectangle or a
/// circle, never both and never neither (R4-14). The carried shape is
/// validated as well: corners and center against the coordinate
/// ranges, and the circle radius against the bias bounds for a bias
/// or the strict bounds for a restriction (a zero radius restriction
/// circle fails, R4-21). Shared by Text Search and Autocomplete,
/// whose location types differ but whose rules and error wording are
/// the same; `label` names the field in the message.
fn validate_location_shape(
    label: &str,
    rectangle: &Option<Viewport>,
    circle: &Option<Circle>,
    restriction: bool,
) -> Result<(), Error> {
    match (rectangle, circle) {
        (Some(_), Some(_)) => Err(Error::config(format!(
            "{label} carries either a rectangle or a circle, not both"
        ))),
        (None, None) => Err(Error::config(format!(
            "{label} must carry a rectangle or a circle"
        ))),
        (Some(rectangle), None) => validate_viewport(rectangle, label),
        (None, Some(circle)) => validate_circle(circle, &format!("{label} circle"), restriction),
    }
}

/// Percent encode one URL path segment. Unreserved characters and the
/// base64url characters place ids use pass through unchanged.
fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

/// Percent encode a photo resource name segment by segment, keeping
/// the structural slashes. Segments are validated before this runs;
/// encoding is the second line of defense, so a future validator gap
/// still cannot change the request path.
fn encode_photo_name(photo_name: &str) -> String {
    let mut out = String::new();
    for (index, segment) in photo_name.split('/').enumerate() {
        if index > 0 {
            out.push('/');
        }
        out.push_str(&encode_path_segment(segment));
    }
    out
}

/// The media type of a declared content type, the part before
/// any parameters, trimmed and case folded, because media types
/// are case insensitive. Both photo content type judges read
/// this one folded form, computed once at the photo seat
/// (audit A50-040).
fn media_type_of(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Whether a declared content type claims an image at all, judged
/// the same way the signature check behind this gate judges the
/// same value (R20-RT1). The input is the folded media type from
/// [`media_type_of`]. The gate previously tested the raw header
/// text for a lowercase prefix while the signature check folded
/// case, so a legal IMAGE/PNG carrying a genuine image was refused
/// at the gate even though the check behind it would have accepted
/// the same value.
fn declares_image(media_type: &str) -> bool {
    media_type.starts_with("image/")
}

/// Check a downloaded photo body against the format its content type
/// claims. The check is fail closed (R18-A4): only the formats with
/// a fixed signature this client verifies (JPEG, PNG, GIF, WebP) may
/// pass, and every other claimed type is refused, image/svg+xml
/// explicitly included, because an unchecked claim lets a redirect
/// target hand the caller an active document, an SVG carrying
/// script, as a photo. The permissive posture this replaces was the
/// described Round 2 design; the script bearing SVG probe in Round
/// 18 is the evidence that reopened it. A body shorter than the
/// signature or not matching it is a decode failure, not an image.
fn validate_photo_magic(bytes: &[u8], media_type: Option<&str>, status: u16) -> Result<(), Error> {
    let matches_claim = match media_type {
        Some("image/jpeg") => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        Some("image/png") => bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]),
        Some("image/gif") => bytes.starts_with(b"GIF8"),
        Some("image/webp") => {
            bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
        }
        Some(other) => {
            return Err(Error::Decode {
                detail: format!(
                    "photo endpoint returned an image type this client cannot verify: {other}"
                ),
                status: Some(status),
                source: None,
            });
        }
        None => {
            return Err(Error::Decode {
                detail: "photo endpoint returned no content type; refusing to treat the body as an image".to_owned(),
                status: Some(status),
                source: None,
            });
        }
    };
    if matches_claim {
        Ok(())
    } else {
        Err(Error::Decode {
            detail: format!(
                "photo body does not match its declared content type {}",
                media_type.unwrap_or_default()
            ),
            status: Some(status),
            source: None,
        })
    }
}

fn validate_photo_params(
    photo_name: &str,
    max_width_px: Option<u32>,
    max_height_px: Option<u32>,
) -> Result<(), Error> {
    // The documented shape is exactly places/{id}/photos/{ref}: four
    // segments, no more path separators than the structure carries,
    // and neither id nor reference empty.
    let segments: Vec<&str> = photo_name.split('/').collect();
    let shape_ok = segments.len() == 4
        && segments[0] == "places"
        && segments[2] == "photos"
        && !segments[1].is_empty()
        && !segments[3].is_empty();
    if !shape_ok {
        return Err(Error::config(format!(
            "invalid photo resource name: {photo_name:?} (expected places/{{id}}/photos/{{ref}})"
        )));
    }
    // Nothing in a valid name can reshape the URL or the query string,
    // and no segment may be a dot segment that collapses the path.
    // Whitespace is refused on the same terms as the place id check:
    // no valid resource name carries it, and accepting it sent the
    // name to the wire percent-encoded where the API answered with
    // its own not-found error instead of the local refusal the other
    // invalid shapes get (audit round 2, A50-007).
    if photo_name
        .chars()
        .any(|c| matches!(c, '?' | '#' | '%' | '\\') || c.is_control() || c.is_whitespace())
        || segments.iter().any(|seg| *seg == ".." || *seg == ".")
    {
        return Err(Error::config(format!(
            "invalid photo resource name: {photo_name:?} (unexpected characters or path segments)"
        )));
    }
    if max_width_px.is_none() && max_height_px.is_none() {
        return Err(Error::config(
            "place_photo requires max_width_px or max_height_px",
        ));
    }
    for (label, value) in [
        ("max_width_px", max_width_px),
        ("max_height_px", max_height_px),
    ] {
        if let Some(v) = value {
            if v == 0 || v > 4800 {
                return Err(Error::config(format!(
                    "{label} must be in 1..=4800, got {v}"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::LatLng;
    use crate::test_support::nested_arrays;

    fn test_client() -> Client {
        Client::builder("test-key")
            .base_url("http://127.0.0.1:9/v1")
            .build()
            .unwrap()
    }

    #[test]
    fn builder_rejects_empty_api_key() {
        assert_eq!(Client::new("  ").unwrap_err().kind(), "config");
        assert_eq!(Client::new("").unwrap_err().kind(), "config");
    }

    #[test]
    fn builder_default_timeout_is_the_named_constant() {
        // Audit A50-030: the ten second default is the named
        // constant, and the builder carries it untouched.
        assert_eq!(DEFAULT_TIMEOUT, Duration::from_secs(10));
        assert_eq!(Client::builder("test-key").timeout, DEFAULT_TIMEOUT);
    }

    #[test]
    fn configuration_reads_back_from_builder_and_client() {
        // Audit A50-030 (getters half): the effective configuration
        // reads back from the builder and from the built client.
        // The API key never reads back. It is the one secret these
        // types hold, and the Debug impls redact it on the same
        // terms.
        let builder = Client::builder("test-key")
            .base_url("http://127.0.0.1:9")
            .timeout(Duration::from_secs(3))
            .max_response_bytes(1024);
        assert_eq!(builder.effective_base_url(), "http://127.0.0.1:9");
        assert_eq!(builder.effective_timeout(), Duration::from_secs(3));
        assert_eq!(builder.effective_max_response_bytes(), 1024);
        let client = builder.build().unwrap();
        assert_eq!(client.effective_max_response_bytes(), 1024);
        assert!(client
            .effective_base_url()
            .starts_with("http://127.0.0.1:9"));
    }

    #[test]
    fn builder_rejects_api_key_that_cannot_be_a_header() {
        // A control character would make header construction drop the key
        // silently; the builder now fails instead (F13).
        assert_eq!(Client::new("bad\nkey").unwrap_err().kind(), "config");
        assert_eq!(Client::new("bad\u{1}key").unwrap_err().kind(), "config");
    }

    #[test]
    fn debug_output_never_prints_the_api_key() {
        // R18-A1: the builder and the client hold the API key, and a
        // derived Debug would print it in full. The hand written
        // impls print a redaction marker instead. A distinctive key
        // makes the assertion fail on any leak of the value itself,
        // not on a substring the surrounding text could contain.
        let key = "DISTINCTIVE-KEY-9f8e7d6c";
        let shown = format!("{:?}", Client::builder(key));
        assert!(
            !shown.contains(key),
            "builder Debug leaked the key: {shown}"
        );
        assert!(shown.contains("<redacted>"), "{shown}");
        let client = Client::builder(key)
            .base_url("http://127.0.0.1:9/v1")
            .build()
            .unwrap();
        let shown = format!("{client:?}");
        assert!(!shown.contains(key), "client Debug leaked the key: {shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
    }

    #[test]
    fn headers_carry_api_key_and_field_mask() {
        let client = test_client();
        let mask = FieldMask::new(vec!["places.id".to_owned()]).unwrap();
        let headers = client.headers(Some(&mask));
        assert_eq!(headers.get("x-goog-api-key").unwrap(), "test-key");
        assert_eq!(headers.get("x-goog-fieldmask").unwrap(), "places.id");
        let bare = client.headers(None);
        assert!(bare.get("x-goog-fieldmask").is_none());
    }

    #[test]
    fn base_url_trailing_slash_is_trimmed() {
        let client = Client::builder("k")
            .base_url("http://localhost:8080/v1/")
            .build()
            .unwrap();
        assert_eq!(client.base_url, "http://localhost:8080/v1");
    }

    #[test]
    fn base_url_with_query_or_fragment_is_a_config_error() {
        // R4-02: these used to build, and the query form silently
        // rerouted every request (the endpoint path landed inside the
        // query string) while the wrong empty reply decoded as a
        // legitimate empty result.
        for bad in [
            "http://localhost:8080/v1?tenant=acme",
            "http://localhost:8080/v1#frag",
            "localhost:8080/v1",
            "ftp://localhost:8080/v1",
        ] {
            assert_eq!(
                Client::builder("k")
                    .base_url(bad)
                    .build()
                    .unwrap_err()
                    .kind(),
                "config",
                "{bad}"
            );
        }
    }

    #[test]
    fn base_url_with_userinfo_is_a_config_error() {
        // Userinfo in the base used to build silently, and the HTTP
        // layer turned it into an Authorization Basic header sent to
        // the API host on every request.
        for bad in [
            "http://user:pass@127.0.0.1:9/v1",
            "http://user@127.0.0.1:9/v1",
            "http://:pass@127.0.0.1:9/v1",
        ] {
            assert_eq!(
                Client::builder("k")
                    .base_url(bad)
                    .build()
                    .unwrap_err()
                    .kind(),
                "config",
                "{bad}"
            );
        }
    }

    #[test]
    fn base_url_http_requires_a_loopback_host() {
        // R18-A5: plain http sends the API key header and the photo
        // key query in clear text, so it is refused for network
        // hosts and kept for the loopback shapes the local stub
        // configuration uses.
        for bad in [
            "http://example.com/v1",
            "http://192.0.2.10/v1",
            "http://[2001:db8::1]/v1",
            // A name that merely contains the loopback name is a
            // network host, not a loopback one.
            "http://evillocalhost.com/v1",
            "http://localhost.example.com/v1",
            // Audit A50-127: a NAT64 local-use spelling whose
            // two candidate deliveries split between loopback
            // and another host gains no cleartext trust from
            // the loopback position. The first carries
            // loopback in its routed position and 8.8.8.8 in
            // its last 32 bits, the second 10.0.0.1 routed
            // and loopback low.
            "http://[64:ff9b:1:7f00:0:100:808:808]/v1",
            "http://[64:ff9b:1:a00:0:100:7f00:1]/v1",
        ] {
            assert_eq!(
                Client::builder("k")
                    .base_url(bad)
                    .build()
                    .unwrap_err()
                    .kind(),
                "config",
                "{bad}"
            );
        }
        for good in [
            "http://127.0.0.1:9/v1",
            "http://localhost:8080/v1",
            // Audit A50-182: the loopback name's other accepted
            // shapes build as well, a subdomain of it, the
            // trailing dot form, and the uppercase form.
            "http://foo.localhost:9/v1",
            "http://localhost.:9/v1",
            "http://LOCALHOST:9/v1",
            "http://[::1]:8080/v1",
            // The mapped spelling of the loopback address is
            // judged by the address it embeds, so it builds as the
            // loopback it names (Round 18 landing red team).
            "http://[::ffff:127.0.0.1]:8080/v1",
            // The parser canonicalises a hex IPv4 spelling to the
            // dotted loopback form, and classification reads the
            // parsed host, so this builds as the loopback it names
            // (red team R3).
            "http://0x7f.1:9/v1",
            "https://example.com/v1",
        ] {
            assert!(
                Client::builder("k").base_url(good).build().is_ok(),
                "{good}"
            );
        }
    }

    #[test]
    fn base_url_translation_spellings_are_judged_by_the_embedded_address() {
        // Round 78: base URL parsing reads the same embedded
        // address recovery as the redirect screen, so a plain http
        // base naming a translation spelling of a private address
        // is refused at construction under the same loopback only
        // rule its dotted spelling fails, and a translation
        // spelling of the loopback address builds as the loopback
        // it names.
        for bad in [
            "http://10.0.0.1/v1",
            "http://[64:ff9b::a00:1]/v1",
            "http://[64:ff9b:1::a00:1]/v1",
            "http://[64:ff9b:1:a00:1:0:0:0]/v1",
            "http://[64:ff9b:1:a00:0:100::]/v1",
            "http://[::ffff:0:a00:1]/v1",
        ] {
            assert_eq!(
                Client::builder("k")
                    .base_url(bad)
                    .build()
                    .unwrap_err()
                    .kind(),
                "config",
                "{bad}"
            );
        }
        for good in [
            "http://[64:ff9b::7f00:1]:8080/v1",
            "http://[64:ff9b:1::7f00:1]:8080/v1",
            "http://[64:ff9b:1:7f00:1:0:0:0]:8080/v1",
            "http://[64:ff9b:1:7f00:0:100::]:8080/v1",
            "http://[::ffff:0:7f00:1]:8080/v1",
        ] {
            assert!(
                Client::builder("k").base_url(good).build().is_ok(),
                "{good}"
            );
        }
    }

    #[test]
    fn base_url_dot_segments_cannot_escape_the_prefix() {
        // R4-02: parsing resolves dot segments, so the stored base is
        // the normalized prefix and appended endpoint paths stay in it.
        let client = Client::builder("k")
            .base_url("http://127.0.0.1:9/a/../v1")
            .build()
            .unwrap();
        assert_eq!(client.base_url, "http://127.0.0.1:9/v1");
        let client = Client::builder("k")
            .base_url("http://127.0.0.1:9/v1/./")
            .build()
            .unwrap();
        assert_eq!(client.base_url, "http://127.0.0.1:9/v1");
    }

    #[test]
    fn builder_rejects_zero_max_response_bytes() {
        // R4-20: a zero cap used to build and then fail every call as
        // a misleading decode error.
        let err = Client::builder("k")
            .max_response_bytes(0)
            .build()
            .unwrap_err();
        assert_eq!(err.kind(), "config");
    }

    #[test]
    fn retry_after_parses_delta_seconds_and_http_dates() {
        // R4-25: both header forms are read; a past date is zero.
        // Round 24: the value is float seconds end to end, fractional
        // deltas keep their fraction, and a negative delta is unread.
        let now = httpdate::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        assert_eq!(parse_retry_after("7", now), Some(7.0));
        assert_eq!(parse_retry_after("7.5", now), Some(7.5));
        assert_eq!(parse_retry_after("-3", now), None);
        assert_eq!(
            parse_retry_after("Thu, 06 Nov 2994 08:49:37 GMT", now),
            Some(31_556_995_200.0)
        );
        let later = httpdate::parse_http_date("Thu, 06 Nov 2994 08:49:37 GMT").unwrap();
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT", later),
            Some(0.0)
        );
        assert_eq!(parse_retry_after("whenever", now), None);
        // Audit A50-004: the delta form is a plain decimal. The
        // exponent, sign and bare point forms the float parser
        // admits are outside the HTTP grammar and read as absent.
        assert_eq!(parse_retry_after("1e3", now), None);
        assert_eq!(parse_retry_after("+7", now), None);
        assert_eq!(parse_retry_after("7.", now), None);
    }

    fn encoding_headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_ENCODING,
            HeaderValue::from_str(value).unwrap(),
        );
        headers
    }

    fn gzipped(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn gzip_header_matching_names_tokens_case_insensitively() {
        // Round 31, Decoder Minor F4: content coding tokens are
        // case insensitive and the header is a list. The naming
        // check takes both, while the transport's own claim on
        // the body stays the exact lowercase token alone, which
        // is what keeps a body it already decoded from being
        // decoded a second time.
        for value in ["gzip", "GZip", "GZIP", "gzip, identity", "identity, gzip"] {
            let headers = encoding_headers(value);
            assert!(content_encoding_names_gzip(&headers), "{value}");
        }
        for value in ["identity", "xgzip", "gzip2", "deflate"] {
            let headers = encoding_headers(value);
            assert!(!content_encoding_names_gzip(&headers), "{value}");
        }
        assert!(transport_decoded_gzip(&encoding_headers("gzip")));
        for value in ["GZip", "GZIP", "gzip, identity", "identity, gzip"] {
            assert!(!transport_decoded_gzip(&encoding_headers(value)), "{value}");
        }
    }

    #[test]
    fn gzip_transport_judgement_reads_the_first_value_only() {
        // Round 31 landing repair, red team Minor 3: duplicate
        // Content Encoding headers are legal on the wire, and
        // the transport keys its decoding on the first value
        // alone. The guard previously scanned every value, so
        // a case variant first and the exact token second read
        // as already decoded and the body stayed compressed in
        // both engines. The judgement now rests on the first
        // value only, in both orders.
        let mut headers = HeaderMap::new();
        headers.append(
            reqwest::header::CONTENT_ENCODING,
            HeaderValue::from_static("GZip"),
        );
        headers.append(
            reqwest::header::CONTENT_ENCODING,
            HeaderValue::from_static("gzip"),
        );
        assert!(!transport_decoded_gzip(&headers));
        // The naming check still sees the encoding named, so
        // this is the order the core side pass decodes.
        assert!(content_encoding_names_gzip(&headers));
        let mut headers = HeaderMap::new();
        headers.append(
            reqwest::header::CONTENT_ENCODING,
            HeaderValue::from_static("gzip"),
        );
        headers.append(
            reqwest::header::CONTENT_ENCODING,
            HeaderValue::from_static("GZip"),
        );
        assert!(transport_decoded_gzip(&headers));
    }

    #[test]
    fn gunzip_capped_decodes_once_and_bounds_its_output() {
        // One pass only: a twice compressed body decodes to its
        // inner compressed form and keeps it.
        let plain = br#"{"error": {"code": 429}}"#;
        let once = gzipped(plain);
        match gunzip_capped(&once, 1024) {
            Gunzip::Done(out) => assert_eq!(out, plain),
            _ => panic!("a once compressed body must decode whole"),
        }
        let twice = gzipped(&once);
        match gunzip_capped(&twice, 1024) {
            Gunzip::Done(out) => assert_eq!(out, once),
            _ => panic!("one pass over a twice compressed body keeps the inner form"),
        }
        // The cap judges the decompressed form.
        let big = vec![b'x'; 5000];
        let packed = gzipped(&big);
        match gunzip_capped(&packed, 1000) {
            Gunzip::OverCap(out) => assert_eq!(out.len(), 1000),
            _ => panic!("an over cap decompression must report its prefix"),
        }
        // A decompressed form of exactly the cap is not over
        // the cap. The judge fires only past the cap, so the
        // form decodes whole and byte for byte (Round 56 red
        // team Minor 1).
        let exact = vec![b'z'; 1000];
        let packed = gzipped(&exact);
        match gunzip_capped(&packed, 1000) {
            Gunzip::Done(out) => assert_eq!(out, exact),
            _ => panic!("a decompressed form of exactly the cap must decode whole"),
        }
        // A stream that is not gzip fails with no output.
        match gunzip_capped(b"not a gzip stream", 1024) {
            Gunzip::Failed { partial, .. } => assert!(partial.is_empty()),
            _ => panic!("a non gzip body must fail"),
        }
        // A stream cut short yields the prefix it produced
        // before it reports the cut.
        let body = vec![b'y'; 100_000];
        let packed = gzipped(&body);
        let cut = &packed[..packed.len() / 2];
        match gunzip_capped(cut, 1_000_000) {
            Gunzip::Failed { partial, .. } => {
                assert!(!partial.is_empty());
                assert!(body.starts_with(&partial));
                assert!(partial.len() < body.len());
            }
            _ => panic!("a cut stream must fail with its prefix attached"),
        }
    }

    #[test]
    fn public_methods_validate_coordinates_and_shapes() {
        // R4-03, R4-14, R4-21 through the public methods: every one of
        // these used to reach the wire (NaN as JSON null, out-of-range
        // unchanged, a shapeless location, a zero radius restriction).
        let client = test_client();
        let nearby = |center: LatLng, radius: f64| NearbySearchRequest {
            location_restriction: crate::models::LocationRestriction {
                circle: Circle { center, radius },
            },
            included_types: None,
            excluded_types: None,
            included_primary_types: None,
            excluded_primary_types: None,
            max_result_count: None,
            language_code: None,
            region_code: None,
            rank_preference: None,
            routing_parameters: None,
            include_future_opening_businesses: None,
        };
        for req in [
            nearby(LatLng::new(f64::NAN, 151.2), 100.0),
            nearby(LatLng::new(91.0, 151.2), 100.0),
            nearby(LatLng::new(-33.86, f64::INFINITY), 100.0),
            nearby(LatLng::new(-33.86, 151.2), f64::NAN),
        ] {
            let err = poll_once(client.nearby_search(&req, None))
                .expect("validation must resolve immediately")
                .unwrap_err();
            assert_eq!(err.kind(), "config");
        }
        // An infinite EV charging rate serializes as null; rejected.
        let req = TextSearchRequest {
            text_query: "charging".to_owned(),
            ev_options: Some(EvOptions {
                minimum_charging_rate_kw: Some(f64::INFINITY),
                connector_types: None,
            }),
            ..Default::default()
        };
        let err = poll_once(client.text_search(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        // A bias carrying neither shape violates the one-shape rule.
        let req = TextSearchRequest {
            text_query: "cafes".to_owned(),
            location_bias: Some(crate::models::TextSearchLocationBias {
                rectangle: None,
                circle: None,
            }),
            ..Default::default()
        };
        let err = poll_once(client.text_search(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        // A zero radius autocomplete restriction circle fails, where a
        // zero radius bias circle stays allowed by the bias rule.
        let req = AutocompleteRequest {
            input: "Bianco".to_owned(),
            location_restriction: Some(crate::models::AutocompleteLocation {
                rectangle: None,
                circle: Some(Circle {
                    center: LatLng::new(-33.86, 151.2),
                    radius: 0.0,
                }),
            }),
            ..Default::default()
        };
        let err = poll_once(client.autocomplete(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        let req = AutocompleteRequest {
            input: "Bianco".to_owned(),
            location_bias: Some(crate::models::AutocompleteLocation {
                rectangle: None,
                circle: Some(Circle {
                    center: LatLng::new(-33.86, 151.2),
                    radius: 0.0,
                }),
            }),
            ..Default::default()
        };
        // And the same bias on the wire succeeds against the stub,
        // proving the valid shape passes validation end to end.
        let stub = Stub::start(|_| stub_json(200, r#"{"suggestions":[]}"#));
        let stub_client = stub.client("k");
        let result = block_on(stub_client.autocomplete(&req, None)).unwrap().0;
        assert!(result.suggestions.is_empty());
    }

    #[test]
    fn public_methods_validate_origins_and_viewport_corners() {
        // The routing origin call sites on Text Search and Nearby
        // Search, the Autocomplete origin, and viewport corners
        // reached through the public methods. Deleting any one of
        // these validation calls sends the future to the network
        // instead of resolving with the config error under one poll.
        let client = test_client();
        let viewport = |low: LatLng, high: LatLng| Viewport {
            low,
            high,
            extra: serde_json::Map::new(),
        };
        let routing = |origin: LatLng| crate::models::RoutingParameters {
            origin: Some(origin),
            travel_mode: None,
            route_modifiers: None,
            routing_preference: None,
        };
        // Text Search routing origin, latitude out of range.
        let req = TextSearchRequest {
            text_query: "cafes".to_owned(),
            routing_parameters: Some(routing(LatLng::new(91.0, 151.2))),
            ..Default::default()
        };
        let err = poll_once(client.text_search(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        // Nearby Search routing origin, longitude not finite.
        let req = NearbySearchRequest {
            location_restriction: crate::models::LocationRestriction {
                circle: Circle {
                    center: LatLng::new(-33.86, 151.2),
                    radius: 100.0,
                },
            },
            included_types: None,
            excluded_types: None,
            included_primary_types: None,
            excluded_primary_types: None,
            max_result_count: None,
            language_code: None,
            region_code: None,
            rank_preference: None,
            routing_parameters: Some(routing(LatLng::new(-33.86, f64::NAN))),
            include_future_opening_businesses: None,
        };
        let err = poll_once(client.nearby_search(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        // Autocomplete origin, longitude out of range.
        let req = AutocompleteRequest {
            input: "Bianco".to_owned(),
            origin: Some(LatLng::new(-33.86, 181.0)),
            ..Default::default()
        };
        let err = poll_once(client.autocomplete(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        // Text Search bias rectangle, low corner latitude out of range.
        let req = TextSearchRequest {
            text_query: "cafes".to_owned(),
            location_bias: Some(crate::models::TextSearchLocationBias {
                rectangle: Some(viewport(
                    LatLng::new(-91.0, 151.2),
                    LatLng::new(-33.0, 152.0),
                )),
                circle: None,
            }),
            ..Default::default()
        };
        let err = poll_once(client.text_search(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        // Text Search restriction rectangle, high corner not finite.
        let req = TextSearchRequest {
            text_query: "cafes".to_owned(),
            location_restriction: Some(crate::models::TextSearchLocationRestriction {
                rectangle: viewport(LatLng::new(-34.0, 151.0), LatLng::new(-33.0, f64::INFINITY)),
            }),
            ..Default::default()
        };
        let err = poll_once(client.text_search(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        // Autocomplete restriction rectangle, high corner out of range.
        let req = AutocompleteRequest {
            input: "Bianco".to_owned(),
            location_restriction: Some(crate::models::AutocompleteLocation {
                rectangle: Some(viewport(
                    LatLng::new(-34.0, 151.0),
                    LatLng::new(91.0, 152.0),
                )),
                circle: None,
            }),
            ..Default::default()
        };
        let err = poll_once(client.autocomplete(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
    }

    #[test]
    fn text_search_sends_the_built_request_to_the_wire() {
        // Drives Client::text_search itself against the recording
        // stub (R4-28). The previous version rebuilt the request by
        // hand from the client's internals and asserted on its own
        // construction, so a change to the endpoint path, a dropped
        // mask header or a broken body serialization inside
        // text_search would have failed nothing.
        let stub = Stub::start(|_| stub_json(200, r#"{"places":[]}"#));
        let client = stub.client("test-key");
        let req = TextSearchRequest {
            text_query: "pizza in Sydney".to_owned(),
            ..Default::default()
        };
        let result = block_on(client.text_search(&req, None)).unwrap().0;
        assert!(result.places.is_empty());
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        let sent = &requests[0];
        assert_eq!(sent.method, "POST");
        assert_eq!(sent.path, "/v1/places:searchText");
        assert_eq!(sent.header("x-goog-api-key"), Some("test-key"));
        let mask = FieldMask::text_search_default();
        assert_eq!(sent.header("x-goog-fieldmask"), Some(mask.header_value()));
        let body: serde_json::Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!(body["textQuery"], "pizza in Sydney");
    }

    #[test]
    fn place_id_validation() {
        assert!(validate_place_id("ChIJrTLr-GyuEmsRBfy61i59si0").is_ok());
        assert_eq!(validate_place_id("").unwrap_err().kind(), "config");
        assert_eq!(
            validate_place_id("places/ChIJ").unwrap_err().kind(),
            "config"
        );
        assert_eq!(validate_place_id("has space").unwrap_err().kind(), "config");
    }

    #[test]
    fn place_id_validation_rejects_url_hostile_ids() {
        // Each of these reshaped the request URL when it was only
        // interpolated: query injection, fragment truncation, path
        // collapse, and pre-encoded traversal.
        for hostile in [
            "ChIJ?sessionToken=evil",
            "ChIJ#fragment",
            ".",
            "..",
            "ChIJ%2e%2e",
            "back\\slash",
            "tab\tchar",
        ] {
            assert_eq!(
                validate_place_id(hostile).unwrap_err().kind(),
                "config",
                "{hostile}"
            );
        }
    }

    #[test]
    fn circle_radius_validation() {
        assert!(validate_circle_radius(1.0).is_ok());
        assert!(validate_circle_radius(50_000.0).is_ok());
        assert!(validate_circle_radius(0.0).is_err());
        assert!(validate_circle_radius(50_001.0).is_err());
    }

    #[test]
    fn photo_param_validation() {
        let name = "places/ChIJ/photos/ATJ83zh8";
        assert!(validate_photo_params(name, Some(400), None).is_ok());
        assert!(validate_photo_params(name, None, Some(4800)).is_ok());
        // No dimensions at all is a client-side error.
        assert_eq!(
            validate_photo_params(name, None, None).unwrap_err().kind(),
            "config"
        );
        // Out-of-range dimensions.
        assert!(validate_photo_params(name, Some(0), None).is_err());
        assert!(validate_photo_params(name, Some(4801), None).is_err());
        // Malformed resource names.
        assert!(validate_photo_params("ChIJ", Some(1), None).is_err());
        assert!(validate_photo_params("places/ChIJ", Some(1), None).is_err());
    }

    #[test]
    fn photo_name_validation_rejects_whitespace() {
        // Audit round 2, A50-007: the place id check refuses any
        // whitespace, and the photo name check refuses it on the
        // same terms, where a spaced name used to pass validation
        // and reach the wire percent-encoded inside one segment.
        for spaced in [
            "places/Ch IJ/photos/ref",
            "places/ChIJ/photos/re f",
            "places/ChIJ/photos/ref ",
        ] {
            assert_eq!(
                validate_photo_params(spaced, Some(1), None)
                    .unwrap_err()
                    .kind(),
                "config",
                "{spaced}"
            );
        }
    }

    #[test]
    fn photo_name_validation_rejects_traversal_and_forgery() {
        // The traversal form escaped the media path entirely (with the
        // API key query attached); the forged form smuggled a second
        // key parameter; the rest break the documented shape.
        for hostile in [
            "places/ChIJ/photos/../../../../etc/passwd",
            "places/../photos/x",
            "places/ChIJ/photos/ref?key=forged",
            "places/ChIJ/photos/ref#frag",
            "places/ChIJ/photos/re%2f",
            "places/ChIJ/photos/ref/extra",
            "places//photos/ref",
            "places/ChIJ/photos/",
            "places/ChIJ/images/ref",
        ] {
            assert_eq!(
                validate_photo_params(hostile, Some(1), None)
                    .unwrap_err()
                    .kind(),
                "config",
                "{hostile}"
            );
        }
    }

    #[test]
    fn photo_content_type_gate_judges_case_like_the_magic_check() {
        // Differently cased spellings of an image type claim an
        // image (R20-RT1), as do parameterized and padded spellings
        // the signature check behind the gate already tolerates.
        // The fold lives in media_type_of and the gate reads its
        // output, the same folded form the magic check reads
        // (audit A50-040).
        for claimed in [
            "image/png",
            "IMAGE/PNG",
            "Image/Jpeg",
            "IMAGE/JPEG",
            "image/png; charset=binary",
            "IMAGE/PNG; CHARSET=BINARY",
            " image/webp ",
        ] {
            assert!(declares_image(&media_type_of(claimed)), "{claimed}");
        }
        // A refused type stays refused in any case spelling, and a
        // value with no image prefix at all never claims an image.
        for claimed in ["text/html", "TEXT/HTML", "application/json", "image", ""] {
            assert!(!declares_image(&media_type_of(claimed)), "{claimed}");
        }
    }

    #[test]
    fn photo_magic_must_match_the_declared_type() {
        let png = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2];
        assert!(validate_photo_magic(&png, Some("image/png"), 200).is_ok());
        assert!(
            validate_photo_magic(&png, Some(&media_type_of("image/png; charset=binary")), 200)
                .is_ok()
        );
        // A one byte body claims PNG and matches nothing.
        assert_eq!(
            validate_photo_magic(&[0x89], Some("image/png"), 200)
                .unwrap_err()
                .kind(),
            "decode"
        );
        // JPEG bytes under a PNG claim fail; under their own claim pass.
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 9, 9];
        assert!(validate_photo_magic(&jpeg, Some("image/png"), 200).is_err());
        assert!(validate_photo_magic(&jpeg, Some("image/jpeg"), 200).is_ok());
        // GIF and WebP bodies pass under their own claims.
        let gif = b"GIF89a....".to_vec();
        assert!(validate_photo_magic(&gif, Some("image/gif"), 200).is_ok());
        let webp = b"RIFF\x04\x00\x00\x00WEBP".to_vec();
        assert!(validate_photo_magic(&webp, Some("image/webp"), 200).is_ok());
        // Fail closed (R18-A4): every other claim is refused,
        // including a script bearing SVG, an honest but unverifiable
        // AVIF, and a missing type.
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
        assert_eq!(
            validate_photo_magic(svg, Some("image/svg+xml"), 200)
                .unwrap_err()
                .kind(),
            "decode"
        );
        assert!(validate_photo_magic(&[1, 2, 3], Some("image/avif"), 200).is_err());
        assert!(validate_photo_magic(&[1, 2, 3], None, 200).is_err());
    }

    /// Poll a future once with a no-op waker. Validation failures
    /// return before the first await point, so public method entry
    /// points can be tested without a runtime or a server.
    fn poll_once<F: std::future::Future>(fut: F) -> Option<F::Output> {
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake};
        struct Noop;
        impl Wake for Noop {
            fn wake(self: Arc<Self>) {}
        }
        let waker = std::task::Waker::from(Arc::new(Noop));
        let mut cx = Context::from_waker(&waker);
        let mut fut = Box::pin(fut);
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(value) => Some(value),
            Poll::Pending => None,
        }
    }

    #[test]
    fn public_methods_validate_before_any_request() {
        // These go through the public methods, not the free helpers,
        // so a dropped validation call inside a method fails here.
        let client = test_client();
        let err = poll_once(client.place_details("ChIJ?sessionToken=evil", None, None, None, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        let err = poll_once(client.place_photo(
            "places/ChIJ/photos/../../../../etc/passwd",
            Some(100),
            None,
            false,
        ))
        .expect("validation must resolve immediately")
        .unwrap_err();
        assert_eq!(err.kind(), "config");
        let req = TextSearchRequest {
            text_query: "   ".to_owned(),
            ..Default::default()
        };
        let err = poll_once(client.text_search(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
        let req = TextSearchRequest {
            text_query: "cafes".to_owned(),
            page_size: Some(0),
            ..Default::default()
        };
        let err = poll_once(client.text_search(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
    }

    #[test]
    fn nearby_search_rejects_an_invalid_circle_before_any_request() {
        // Drives Client::nearby_search itself (R4-28). The previous
        // version called the free radius validator directly, so
        // deleting the validation call from nearby_search would have
        // failed nothing. Validation resolves before any request is
        // attempted, so the call must complete with the config error
        // under a single poll; if validation is dropped, the future
        // proceeds to the network and the poll stays pending.
        let client = test_client();
        let req = NearbySearchRequest {
            location_restriction: crate::models::LocationRestriction {
                circle: crate::models::Circle {
                    center: LatLng::new(0.0, 0.0),
                    radius: -5.0,
                },
            },
            included_types: None,
            excluded_types: None,
            included_primary_types: None,
            excluded_primary_types: None,
            max_result_count: None,
            language_code: None,
            region_code: None,
            rank_preference: None,
            routing_parameters: None,
            include_future_opening_businesses: None,
        };
        let err = poll_once(client.nearby_search(&req, None))
            .expect("validation must resolve immediately")
            .unwrap_err();
        assert_eq!(err.kind(), "config");
    }

    #[test]
    fn min_rating_range_validation() {
        assert!(validate_min_rating(None).is_ok());
        assert!(validate_min_rating(Some(0.0)).is_ok());
        assert!(validate_min_rating(Some(5.0)).is_ok());
        assert!(validate_min_rating(Some(5.5)).is_err());
        assert!(validate_min_rating(Some(-0.5)).is_err());
    }

    #[test]
    fn nearby_max_result_count_validation() {
        assert!(validate_max_result_count(None).is_ok());
        assert!(validate_max_result_count(Some(1)).is_ok());
        assert!(validate_max_result_count(Some(20)).is_ok());
        assert!(validate_max_result_count(Some(0)).is_err());
        assert!(validate_max_result_count(Some(21)).is_err());
    }

    #[test]
    fn page_size_validation() {
        assert!(validate_page_size(None).is_ok());
        assert!(validate_page_size(Some(1)).is_ok());
        assert!(validate_page_size(Some(20)).is_ok());
        assert!(validate_page_size(Some(0)).is_err());
        assert!(validate_page_size(Some(21)).is_err());
    }

    #[test]
    fn session_token_validation() {
        assert!(validate_session_token("dGhpcyBpcyBhIHRva2Vu").is_ok());
        assert!(validate_session_token("").is_err());
        assert!(validate_session_token(&"a".repeat(37)).is_err());
        assert!(validate_session_token("has space").is_err());
        assert!(validate_session_token("plus+slash/").is_err());
    }

    #[test]
    fn path_segment_encoding_leaves_valid_ids_alone() {
        assert_eq!(
            encode_path_segment("ChIJrTLr-GyuEmsRBfy61i59si0"),
            "ChIJrTLr-GyuEmsRBfy61i59si0"
        );
        assert_eq!(encode_path_segment("a b"), "a%20b");
        assert_eq!(encode_path_segment("a?b"), "a%3Fb");
    }

    // -- Recording HTTP stub --------------------------------------------
    //
    // A minimal HTTP server on a loopback port: every request is
    // recorded (method, path, headers, body) and answered by the
    // test's handler, so tests assert on what actually went over the
    // wire. Responses end the connection, keeping one request per
    // connection and the ordering simple.

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl RecordedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    struct StubResponse {
        status: u16,
        content_type: Option<String>,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        /// Write these bytes verbatim instead of a composed response
        /// (for malformed and truncated wire shapes).
        raw: Option<Vec<u8>>,
        /// Split the write of the final response bytes at this
        /// offset, flushing and pausing between the two writes so
        /// the peer reads the response as two chunks (for chunk
        /// boundary shapes).
        split_write_at: Option<usize>,
    }

    fn stub_json(status: u16, body: &str) -> StubResponse {
        StubResponse {
            status,
            content_type: Some("application/json".to_owned()),
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
            raw: None,
            split_write_at: None,
        }
    }

    struct Stub {
        base_url: String,
        requests: std::sync::Arc<std::sync::Mutex<Vec<RecordedRequest>>>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Stub {
        fn start(
            handler: impl Fn(&RecordedRequest) -> StubResponse + Send + Sync + 'static,
        ) -> Stub {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let handler = std::sync::Arc::new(handler);
            let thread = {
                let requests = requests.clone();
                let stop = stop.clone();
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let mut stream = match listener.accept() {
                            Ok((stream, _)) => stream,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                std::thread::sleep(std::time::Duration::from_millis(2));
                                continue;
                            }
                            Err(_) => break,
                        };
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 8192];
                        let mut header_end = None;
                        let mut content_length = 0usize;
                        loop {
                            match stream.read(&mut chunk) {
                                Ok(0) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&chunk[..n]);
                                    if header_end.is_none() {
                                        if let Some(pos) =
                                            buf.windows(4).position(|w| w == b"\r\n\r\n")
                                        {
                                            header_end = Some(pos + 4);
                                            let head =
                                                String::from_utf8_lossy(&buf[..pos]).into_owned();
                                            for line in head.lines().skip(1) {
                                                if let Some((k, v)) = line.split_once(':') {
                                                    if k.trim()
                                                        .eq_ignore_ascii_case("content-length")
                                                    {
                                                        content_length =
                                                            v.trim().parse().unwrap_or(0);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(end) = header_end {
                                        if buf.len() >= end + content_length {
                                            break;
                                        }
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let Some(end) = header_end else { continue };
                        let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                        let mut lines = head.lines();
                        let request_line = lines.next().unwrap_or_default().to_owned();
                        let mut parts = request_line.split_whitespace();
                        let recorded = RecordedRequest {
                            method: parts.next().unwrap_or_default().to_owned(),
                            path: parts.next().unwrap_or_default().to_owned(),
                            headers: lines
                                .filter_map(|line| {
                                    line.split_once(':')
                                        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                                })
                                .collect(),
                            body: buf[end..].to_vec(),
                        };
                        let response = handler(&recorded);
                        requests.lock().unwrap().push(recorded);
                        let bytes = if let Some(raw) = &response.raw {
                            raw.clone()
                        } else {
                            let reason = match response.status {
                                200 => "OK",
                                301 => "Moved Permanently",
                                302 => "Found",
                                307 => "Temporary Redirect",
                                308 => "Permanent Redirect",
                                404 => "Not Found",
                                500 => "Internal Server Error",
                                _ => "Status",
                            };
                            let mut out = format!(
                                "HTTP/1.1 {} {}\r\ncontent-length: {}\r\nconnection: close\r\n",
                                response.status,
                                reason,
                                response.body.len()
                            );
                            if let Some(ct) = &response.content_type {
                                out.push_str(&format!("content-type: {ct}\r\n"));
                            }
                            for (k, v) in &response.headers {
                                out.push_str(&format!("{k}: {v}\r\n"));
                            }
                            out.push_str("\r\n");
                            let mut bytes = out.into_bytes();
                            bytes.extend_from_slice(&response.body);
                            bytes
                        };
                        if let Some(split) = response.split_write_at {
                            let split = split.min(bytes.len());
                            let _ = stream.write_all(&bytes[..split]);
                            let _ = stream.flush();
                            std::thread::sleep(std::time::Duration::from_millis(250));
                            let _ = stream.write_all(&bytes[split..]);
                            let _ = stream.flush();
                        } else {
                            let _ = stream.write_all(&bytes);
                            let _ = stream.flush();
                        }
                    }
                })
            };
            Stub {
                base_url: format!("http://127.0.0.1:{port}"),
                requests,
                stop,
                thread: Some(thread),
            }
        }

        fn client(&self, api_key: &str) -> Client {
            Client::builder(api_key)
                .base_url(format!("{}/v1", self.base_url))
                .build()
                .unwrap()
        }

        fn requests(&self) -> Vec<RecordedRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for Stub {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    const PNG_BYTES: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];

    #[test]
    fn redirect_on_a_json_endpoint_never_resends_the_api_key() {
        // R4-05: stub A answers a 308 naming stub B; B must receive
        // nothing at all, and the caller sees the redirect as an
        // error, because redirects are not followed on JSON endpoints.
        let target = Stub::start(|_| stub_json(200, r#"{"places":[]}"#));
        let target_location = format!("{}/v1/places:searchText", target.base_url);
        let source = Stub::start(move |_| {
            let mut response = stub_json(308, "");
            response
                .headers
                .push(("location".to_owned(), target_location.clone()));
            response
        });
        let client = source.client("secret-key");
        let req = TextSearchRequest {
            text_query: "cafes".to_owned(),
            ..Default::default()
        };
        let err = block_on(client.text_search(&req, None)).unwrap_err();
        assert_eq!(err.kind(), "api");
        assert_eq!(err.status_code(), Some(308));
        assert!(target.requests().is_empty());
    }

    #[test]
    fn photo_follows_redirects_and_requires_an_image_content_type() {
        // R4-06: the photo endpoint's redirect is followed manually to
        // the image host, and its bytes are accepted. The same bytes
        // with no declared content type are refused.
        let image = Stub::start(|_| StubResponse {
            status: 200,
            content_type: Some("image/png".to_owned()),
            headers: Vec::new(),
            body: PNG_BYTES.to_vec(),
            raw: None,
            split_write_at: None,
        });
        let image_location = format!("{}/img", image.base_url);
        let media = Stub::start(move |_| {
            let mut response = stub_json(302, "");
            response
                .headers
                .push(("location".to_owned(), image_location.clone()));
            response
        });
        let client = media.client("k");
        let result =
            block_on(client.place_photo("places/ChIJ/photos/ref", Some(100), None, false)).unwrap();
        match result.0 {
            PhotoMedia::Bytes(photo) => {
                assert_eq!(photo.bytes, PNG_BYTES);
                assert_eq!(photo.content_type.as_deref(), Some("image/png"));
            }
            PhotoMedia::Uri(_) => panic!("expected downloaded bytes"),
        }
        assert_eq!(image.requests().len(), 1);
        // The redirect target received exactly what its own URL
        // said: the recorded path is /img with no query string at
        // all, so the key query from the media request was not
        // reattached on the hop, and no API key header was sent.
        let target_requests = image.requests();
        let target = &target_requests[0];
        assert_eq!(target.path, "/img");
        assert!(target.header("x-goog-api-key").is_none());

        let untyped = Stub::start(|_| StubResponse {
            status: 200,
            content_type: None,
            headers: Vec::new(),
            body: b"INTERNAL SERVICE RESPONSE".to_vec(),
            raw: None,
            split_write_at: None,
        });
        let client = untyped.client("k");
        let err = block_on(client.place_photo("places/ChIJ/photos/ref", Some(100), None, false))
            .unwrap_err();
        assert_eq!(err.kind(), "decode");
    }

    #[test]
    fn photo_follows_a_relative_redirect_location() {
        // A relative Location resolves against the current URL. The
        // follow-up request lands on the same host carrying no query
        // string at all, so the key query from the media request is
        // not reattached, and no API key header is sent either.
        let media = Stub::start(|req| {
            if req.path.contains("/media") {
                let mut response = stub_json(302, "");
                response
                    .headers
                    .push(("location".to_owned(), "/rel-img".to_owned()));
                response
            } else {
                StubResponse {
                    status: 200,
                    content_type: Some("image/png".to_owned()),
                    headers: Vec::new(),
                    body: PNG_BYTES.to_vec(),
                    raw: None,
                    split_write_at: None,
                }
            }
        });
        let client = media.client("k");
        let result =
            block_on(client.place_photo("places/ChIJ/photos/ref", Some(100), None, false)).unwrap();
        match result.0 {
            PhotoMedia::Bytes(photo) => assert_eq!(photo.bytes, PNG_BYTES),
            PhotoMedia::Uri(_) => panic!("expected downloaded bytes"),
        }
        let requests = media.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].path, "/rel-img");
        assert!(requests[1].header("x-goog-api-key").is_none());
    }

    #[test]
    fn photo_redirect_limit_refuses_the_eleventh_hop() {
        // An endless redirect chain is followed ten times and then
        // refused: the stub sees the media request plus ten follows,
        // and the caller gets a network error naming the limit. If
        // the hop counter were deleted this chain would never end.
        let media = Stub::start(|req| {
            let mut response = stub_json(302, "");
            if req.path.contains("/media") {
                response
                    .headers
                    .push(("location".to_owned(), "/c/1".to_owned()));
            } else if let Some(n) = req
                .path
                .strip_prefix("/c/")
                .and_then(|n| n.parse::<u32>().ok())
            {
                response
                    .headers
                    .push(("location".to_owned(), format!("/c/{}", n + 1)));
            }
            response
        });
        let client = media.client("k");
        let err = block_on(client.place_photo("places/ChIJ/photos/ref", Some(100), None, false))
            .unwrap_err();
        assert_eq!(err.kind(), "network");
        assert!(err.to_string().contains("too many redirects"), "{err}");
        assert_eq!(media.requests().len(), 11);
    }

    #[test]
    fn redirect_targets_are_screened_against_the_base() {
        // R18-A3: the screening decision table, exercised directly
        // so the https cases need no TLS stub. Each assertion names
        // a hop the unscreened follower used to make.
        let api = reqwest::Url::parse("https://places.googleapis.com/v1").unwrap();
        let stub = reqwest::Url::parse("http://127.0.0.1:8080/v1").unwrap();
        let at = |base: &reqwest::Url, target: &str| {
            screen_redirect_target(base, &reqwest::Url::parse(target).unwrap())
        };
        // The production shape: an https media host is followed.
        assert!(at(&api, "https://lh3.googleusercontent.com/img").is_ok());
        // A downgrade to plain http is refused on any host.
        assert!(at(&api, "http://lh3.googleusercontent.com/img").is_err());
        // Loopback targets are refused from a network base, by
        // literal and by name, over https as much as over http.
        assert!(at(&api, "https://127.0.0.1/img").is_err());
        assert!(at(&api, "https://localhost/img").is_err());
        // Audit A50-182: a subdomain of the loopback name is
        // refused at this seat as well. A hostname is not an IP
        // literal, so the refusal can only be the loopback arm.
        assert!(at(&api, "https://foo.localhost/img").is_err());
        assert!(at(&api, "http://127.0.0.1/img").is_err());
        // Non-public IP literals are refused over https too.
        assert!(at(&api, "https://192.168.1.10/img").is_err());
        assert!(at(&api, "https://169.254.1.1/img").is_err());
        assert!(at(&api, "https://[fd00::1]/img").is_err());
        assert!(at(&api, "https://[::]/img").is_err());
        // IPv6 spellings that embed an IPv4 address are judged by
        // the address they embed (Round 18 landing red team). The
        // screen runs statelessly against the origin on every hop,
        // so each entry here is also the judgement a second or
        // later hop receives. The mapped and compatible spellings
        // of loopback and of a private address are refused like
        // their dotted spellings above.
        assert!(at(&api, "https://[::ffff:127.0.0.1]/img").is_err());
        assert!(at(&api, "https://[::ffff:10.0.0.1]/img").is_err());
        assert!(at(&api, "https://[::127.0.0.1]/img").is_err());
        assert!(at(&api, "https://[::10.0.0.1]/img").is_err());
        // The whole 0.0.0.0/8 this network range is refused, not
        // only the single unspecified address, and so is the
        // 100.64.0.0/10 shared address space.
        assert!(at(&api, "https://0.0.0.1/img").is_err());
        assert!(at(&api, "https://100.64.0.1/img").is_err());
        assert!(at(&api, "https://100.127.0.1/img").is_err());
        // The unwrap and the range edges do not over-refuse. A
        // mapped spelling of a public address is followed, and so
        // is the first address past the shared range.
        assert!(at(&api, "https://[::ffff:8.8.8.8]/img").is_ok());
        assert!(at(&api, "https://100.128.0.1/img").is_ok());
        // Userinfo is refused outright (red team R2).
        assert!(at(&api, "https://user:pass@lh3.googleusercontent.com/img").is_err());
        // Audit A50-183: the password-only form is refused at
        // this seat too, not only at the base URL seat.
        assert!(at(&api, "https://:pass@lh3.googleusercontent.com/img").is_err());
        // Other schemes are refused rather than attempted.
        assert!(at(&api, "ftp://example.com/img").is_err());
        // The local stub configuration: a loopback base may steer
        // to loopback targets, over http as the stub serves them.
        assert!(at(&stub, "http://127.0.0.1:9999/img").is_ok());
        assert!(at(&stub, "http://localhost:9999/img").is_ok());
        // A loopback base gains no reach into the local network and
        // no plaintext reach out of it.
        assert!(at(&stub, "http://192.168.1.10/img").is_err());
        assert!(at(&stub, "https://192.168.1.10/img").is_err());
        assert!(at(&stub, "http://example.com/img").is_err());
        // A later hop in a local chain gains no reach either. The
        // mapped spelling of a private address is refused from the
        // loopback base just as its dotted spelling is.
        assert!(at(&stub, "https://[::ffff:192.168.1.10]/img").is_err());
        // Audit A50-127: a NAT64 local-use spelling carrying
        // 10.0.0.1 in its routed position and loopback in its
        // last 32 bits is judged by both positions at the
        // trust seats. Plain http refuses it, because the
        // private position cannot be trusted as loopback,
        // and https refuses it with the non-public reason
        // the private position earns.
        assert!(at(&stub, "http://[64:ff9b:1:a00:0:100:7f00:1]/img").is_err());
        let err = at(&stub, "https://[64:ff9b:1:a00:0:100:7f00:1]/img").unwrap_err();
        assert!(
            err.to_string()
                .contains("the target is a non-public IP address"),
            "{err}"
        );
    }

    #[test]
    fn redirect_translation_spellings_are_judged_by_the_embedded_address() {
        // Round 78 red team: the NAT64 and IPv4-translated
        // spellings of a private address passed the screen
        // unjudged, because the embedded address recovery read
        // only the mapped and compatible forms. A translator on
        // the network path delivers each of these spellings to
        // the address it embeds, so the screen judges them by
        // that address.
        let api = reqwest::Url::parse("https://places.googleapis.com/v1").unwrap();
        let at = |target: &str| screen_redirect_target(&api, &reqwest::Url::parse(target).unwrap());
        // Each breach spelling of the private address 10.0.0.1 is
        // refused with the non-public reason: the NAT64 well-known
        // prefix, the NAT64 local-use prefix and the
        // IPv4-translated prefix.
        for target in [
            "https://[64:ff9b::a00:1]/x",
            "https://[64:ff9b:1::a00:1]/x",
            "https://[::ffff:0:a00:1]/x",
        ] {
            let err = at(target).unwrap_err();
            assert!(
                err.to_string()
                    .contains("the target is a non-public IP address"),
                "{target}: {err}"
            );
        }
        // The local-use prefix is refused with the embedded
        // address in each of its two positions, the RFC 6052
        // /48 layout and the last 32 bits. The third spelling
        // is 10.0.0.1 under the /48 layout itself, its second
        // half stepping over the reserved u octet.
        for target in [
            "https://[64:ff9b:1:a00:1:0:0:0]/x",
            "https://[64:ff9b:1::a00:1]/x",
            "https://[64:ff9b:1:a00:0:100::]/x",
        ] {
            let err = at(target).unwrap_err();
            assert!(
                err.to_string()
                    .contains("the target is a non-public IP address"),
                "{target}: {err}"
            );
        }
        // The mapped and compatible spellings keep the judgement
        // they already had, refused by the address they embed.
        for target in ["https://[::ffff:10.0.0.1]/x", "https://[::10.0.0.1]/x"] {
            let err = at(target).unwrap_err();
            assert!(
                err.to_string()
                    .contains("the target is a non-public IP address"),
                "{target}: {err}"
            );
        }
        // A translation spelling of a public address is followed,
        // not refused: 64:ff9b::808:808 embeds 8.8.8.8.
        assert!(at("https://[64:ff9b::808:808]/x").is_ok());
        // A loopback address embedded in a translation spelling
        // is judged loopback by the https rule from a non-loopback
        // base, and refused with the loopback reason.
        let err = at("https://[64:ff9b::7f00:1]/x").unwrap_err();
        assert!(
            err.to_string().contains("the target is a loopback address"),
            "{err}"
        );
        // The unspecified address cannot hide behind a public
        // address in the other position of the local-use
        // prefix. Under the /48 layout the first spelling
        // names 0.0.0.0 itself, and under a /96 length the
        // second spelling carries 0.0.0.0 in its last 32 bits,
        // and the dotted form is refused for naming the local
        // host, so both spellings refuse.
        for target in [
            "https://[64:ff9b:1::808:808]/x",
            "https://[64:ff9b:1:808:808::]/x",
        ] {
            let err = at(target).unwrap_err();
            assert!(
                err.to_string()
                    .contains("the target is a non-public IP address"),
                "{target}: {err}"
            );
        }
    }

    #[test]
    fn redirect_tunneling_spellings_are_judged_by_the_embedded_address() {
        // Audit A50-006: the 6to4 and Teredo spellings of a
        // private or loopback address passed the screen
        // unjudged, because the embedded address recovery had
        // no arm for either prefix. Each prefix is allocated
        // to exactly one mechanism, so the screen now judges
        // these spellings by the address they embed, as it
        // already judged the translation spellings.
        let api = reqwest::Url::parse("https://places.googleapis.com/v1").unwrap();
        let at = |target: &str| screen_redirect_target(&api, &reqwest::Url::parse(target).unwrap());
        // The 6to4 spelling of the private address 10.0.0.1,
        // a Teredo spelling whose client address is 10.0.0.1
        // under a public server, and a Teredo spelling whose
        // client address is 10.0.0.1 under a loopback server
        // are all refused with the non-public reason. The
        // third spelling's reason is the discrimination: its
        // server field names a loopback tunnel server, but
        // the delivery goes to the client, so the verdict is
        // the client's and not a loopback one.
        for target in [
            "https://[2002:a00:1::]/x",
            "https://[2001:0:808:808:0:0:f5ff:fffe]/x",
            "https://[2001:0:7f00:1:0:0:f5ff:fffe]/x",
        ] {
            let err = at(target).unwrap_err();
            assert!(
                err.to_string()
                    .contains("the target is a non-public IP address"),
                "{target}: {err}"
            );
        }
        // The loopback address under either tunneling
        // spelling is refused with the loopback reason.
        for target in [
            "https://[2002:7f00:1::]/x",
            "https://[2001:0:808:808:0:0:80ff:fffe]/x",
        ] {
            let err = at(target).unwrap_err();
            assert!(
                err.to_string().contains("the target is a loopback address"),
                "{target}: {err}"
            );
        }
        // Audit A50-179 and A50-180: the remaining non-public
        // classes under both tunneling spellings, the
        // unspecified address, a 0.0.0.0/8 member, link-local,
        // and shared space, are refused with the non-public
        // reason. None of the eight is loopback, so the reason
        // text itself discriminates.
        for target in [
            "https://[2002::]/x",
            "https://[2002:8:808::]/x",
            "https://[2002:a9fe:101::]/x",
            "https://[2002:6440:1::]/x",
            "https://[2001:0:808:808:0:0:ffff:ffff]/x",
            "https://[2001:0:808:808:0:0:fff7:f7f7]/x",
            "https://[2001:0:808:808:0:0:5601:fefe]/x",
            "https://[2001:0:808:808:0:0:9bbf:fffe]/x",
        ] {
            let err = at(target).unwrap_err();
            assert!(
                err.to_string()
                    .contains("the target is a non-public IP address"),
                "{target}: {err}"
            );
        }
        // Tunneling spellings of public addresses are
        // followed, not refused: 2002:808:808:: embeds
        // 8.8.8.8, the second Teredo spelling below delivers
        // to 9.9.9.9 under a public server, and the third
        // delivers to 8.8.8.8 under a private server, whose
        // address names the client's tunnel server and is
        // not judged.
        assert!(at("https://[2002:808:808::]/x").is_ok());
        assert!(at("https://[2001:0:808:808:0:0:f6f6:f6f6]/x").is_ok());
        assert!(at("https://[2001:0:c0a8:101:0:0:f7f7:f7f7]/x").is_ok());
    }

    #[test]
    fn base_url_tunneling_spellings_are_judged_by_the_embedded_address() {
        // Audit A50-006: base URL parsing reads the same
        // embedded address recovery, so a plain http base
        // naming a tunneling spelling of a private address
        // is refused at construction, and a tunneling
        // spelling of the loopback address builds as the
        // loopback it names. The third refused spelling
        // carries a loopback Teredo server field over a
        // private client, and refuses on the client's
        // verdict, because the delivery goes to the client.
        for bad in [
            "http://[2002:a00:1::]/v1",
            "http://[2001:0:808:808:0:0:f5ff:fffe]/v1",
            "http://[2001:0:7f00:1:0:0:f5ff:fffe]/v1",
            // Audit A50-179: a Teredo spelling whose client is
            // the unspecified address, and one whose client is
            // shared space, refuse at this seat as well. Two
            // rows suffice here because the base rule turns on
            // loopback alone.
            "http://[2001:0:808:808:0:0:ffff:ffff]/v1",
            "http://[2001:0:808:808:0:0:9bbf:fffe]/v1",
        ] {
            assert_eq!(
                Client::builder("k")
                    .base_url(bad)
                    .build()
                    .unwrap_err()
                    .kind(),
                "config",
                "{bad}"
            );
        }
        for good in [
            "http://[2002:7f00:1::]:8080/v1",
            "http://[2001:0:808:808:0:0:80ff:fffe]:8080/v1",
        ] {
            assert!(
                Client::builder("k").base_url(good).build().is_ok(),
                "{good}"
            );
        }
    }

    #[test]
    fn embedded_ipv4_extraction_returns_the_rfc_address() {
        // The Round 78 verdict pins judge spellings by the
        // predicates on the extracted address, and every
        // predicate reads the first two octets (the unspecified
        // check alone reads all four), so a wrong third or
        // fourth octet in the routed extraction would pass
        // every verdict pin. These assertions pin the
        // extracted value itself, octet for octet, across the
        // spelling families, including the segment 5 shapes
        // where the RFC 6052 layout puts the fourth octet in
        // the high byte and the low byte carries nothing.
        let cases: [(&str, Option<std::net::Ipv4Addr>); 30] = [
            ("64:ff9b::a00:1", Some(std::net::Ipv4Addr::new(10, 0, 0, 1))),
            (
                "64:ff9b::7f00:1",
                Some(std::net::Ipv4Addr::new(127, 0, 0, 1)),
            ),
            (
                "::ffff:0:c0a8:101",
                Some(std::net::Ipv4Addr::new(192, 168, 1, 1)),
            ),
            (
                "::ffff:c0a8:101",
                Some(std::net::Ipv4Addr::new(192, 168, 1, 1)),
            ),
            (
                "64:ff9b:1:a00:0:100::",
                Some(std::net::Ipv4Addr::new(10, 0, 0, 1)),
            ),
            (
                "64:ff9b:1:7f00:0:100::",
                Some(std::net::Ipv4Addr::new(127, 0, 0, 1)),
            ),
            (
                "64:ff9b:1:a00:0:ff::",
                Some(std::net::Ipv4Addr::new(10, 0, 0, 0)),
            ),
            (
                "64:ff9b:1:102:300:4000:808:808",
                Some(std::net::Ipv4Addr::new(1, 2, 0, 64)),
            ),
            (
                "64:ff9b:1:102:300:4000::",
                Some(std::net::Ipv4Addr::new(0, 0, 0, 0)),
            ),
            (
                "64:ff9b:1:a00:ab00:100::",
                Some(std::net::Ipv4Addr::new(10, 0, 0, 1)),
            ),
            (
                "64:ff9b:1:a00:0:100:7f00:1",
                Some(std::net::Ipv4Addr::new(127, 0, 0, 1)),
            ),
            (
                "64:ff9b:1::808:808",
                Some(std::net::Ipv4Addr::new(0, 0, 0, 0)),
            ),
            (
                "64:ff9b:1:808:808::",
                Some(std::net::Ipv4Addr::new(0, 0, 0, 0)),
            ),
            (
                "64:ff9b:1:808:800:100:a00:1",
                Some(std::net::Ipv4Addr::new(10, 0, 0, 1)),
            ),
            (
                "64:ff9b:1:808:800:100:808:808",
                Some(std::net::Ipv4Addr::new(8, 8, 0, 1)),
            ),
            // Audit A50-006: the 6to4 form reads segments 1
            // and 2, and the Teredo form reads the client
            // address out of the last 32 bits. The Teredo
            // server address is not judged, so the spelling
            // whose server is private and whose client is
            // public extracts to the public client.
            ("2002:7f00:1::", Some(std::net::Ipv4Addr::new(127, 0, 0, 1))),
            ("2002:a00:1::", Some(std::net::Ipv4Addr::new(10, 0, 0, 1))),
            ("2002:808:808::", Some(std::net::Ipv4Addr::new(8, 8, 8, 8))),
            (
                "2001:0:808:808:0:0:f5ff:fffe",
                Some(std::net::Ipv4Addr::new(10, 0, 0, 1)),
            ),
            (
                "2001:0:808:808:0:0:80ff:fffe",
                Some(std::net::Ipv4Addr::new(127, 0, 0, 1)),
            ),
            (
                "2001:0:c0a8:101:0:0:f7f7:f7f7",
                Some(std::net::Ipv4Addr::new(8, 8, 8, 8)),
            ),
            (
                "2001:0:808:808:0:0:f6f6:f6f6",
                Some(std::net::Ipv4Addr::new(9, 9, 9, 9)),
            ),
            // Audit A50-180: the 6to4 classes the dotted pins
            // cover, the unspecified address, a 0.0.0.0/8
            // member, link-local, and shared space.
            ("2002::", Some(std::net::Ipv4Addr::new(0, 0, 0, 0))),
            ("2002:8:808::", Some(std::net::Ipv4Addr::new(0, 8, 8, 8))),
            (
                "2002:a9fe:101::",
                Some(std::net::Ipv4Addr::new(169, 254, 1, 1)),
            ),
            (
                "2002:6440:1::",
                Some(std::net::Ipv4Addr::new(100, 64, 0, 1)),
            ),
            // Audit A50-179: the same four classes as Teredo
            // clients under a public server, the client bits
            // being the last 32 bits XORed with all ones.
            (
                "2001:0:808:808:0:0:ffff:ffff",
                Some(std::net::Ipv4Addr::new(0, 0, 0, 0)),
            ),
            (
                "2001:0:808:808:0:0:fff7:f7f7",
                Some(std::net::Ipv4Addr::new(0, 8, 8, 8)),
            ),
            (
                "2001:0:808:808:0:0:5601:fefe",
                Some(std::net::Ipv4Addr::new(169, 254, 1, 1)),
            ),
            (
                "2001:0:808:808:0:0:9bbf:fffe",
                Some(std::net::Ipv4Addr::new(100, 64, 0, 1)),
            ),
        ];
        for (spelling, expected) in cases {
            let ip: std::net::Ipv6Addr = spelling.parse().unwrap();
            assert_eq!(ipv6_embedded_ipv4(ip), expected, "{spelling}");
        }
        let outside: std::net::Ipv6Addr = "2001:db8::1".parse().unwrap();
        assert_eq!(ipv6_embedded_ipv4(outside), None);
    }

    #[test]
    fn photo_redirect_to_a_userinfo_target_is_refused() {
        // Red team R2: the HTTP layer promotes userinfo in a
        // redirect target into an Authorization Basic header on the
        // followed request. The hop is refused before any request
        // reaches the target, and the password the Location carried
        // appears nowhere in the error.
        let target = Stub::start(|_| StubResponse {
            status: 200,
            content_type: Some("image/png".to_owned()),
            headers: Vec::new(),
            body: PNG_BYTES.to_vec(),
            raw: None,
            split_write_at: None,
        });
        let location = format!(
            "http://user:sekret@{}/img",
            target.base_url.trim_start_matches("http://")
        );
        let media = Stub::start(move |_| {
            let mut response = stub_json(302, "");
            response
                .headers
                .push(("location".to_owned(), location.clone()));
            response
        });
        let client = media.client("k");
        let err = block_on(client.place_photo("places/ChIJ/photos/ref", Some(100), None, false))
            .unwrap_err();
        assert_eq!(err.kind(), "network");
        assert!(err.to_string().contains("redirect:"), "{err}");
        assert!(!err.to_string().contains("sekret"), "{err}");
        assert!(target.requests().is_empty());
    }

    #[test]
    fn photo_redirect_to_a_private_address_is_refused() {
        // R18-A3: a media response steering the client at a private
        // network address is refused at the hop. Nothing listens at
        // the target, so an unscreened follow would surface as a
        // transport failure instead of a screening refusal, and the
        // media stub would still see only its one request either
        // way; the refusal wording is what discriminates.
        let media = Stub::start(|_| {
            let mut response = stub_json(302, "");
            response
                .headers
                .push(("location".to_owned(), "http://192.168.0.1/img".to_owned()));
            response
        });
        let client = media.client("k");
        let err = block_on(client.place_photo("places/ChIJ/photos/ref", Some(100), None, false))
            .unwrap_err();
        assert_eq!(err.kind(), "network");
        assert!(err.to_string().contains("refusing to follow"), "{err}");
        assert_eq!(media.requests().len(), 1);
    }

    #[test]
    fn photo_skip_redirect_empty_object_is_a_decode_error() {
        // R4-06: the JSON photo form applies the identity guard Place
        // Details already had; an empty object is not a photo result.
        let stub = Stub::start(|_| stub_json(200, "{}"));
        let client = stub.client("k");
        let err = block_on(client.place_photo("places/ChIJ/photos/ref", Some(100), None, true))
            .unwrap_err();
        assert_eq!(err.kind(), "decode");
        let stub = Stub::start(|_| {
            stub_json(
                200,
                r#"{"name":"places/ChIJ/photos/ref","photoUri":"https://example.test/img"}"#,
            )
        });
        let client = stub.client("k");
        let result =
            block_on(client.place_photo("places/ChIJ/photos/ref", Some(100), None, true)).unwrap();
        match result.0 {
            PhotoMedia::Uri(media) => {
                assert_eq!(media.photo_uri, "https://example.test/img");
            }
            PhotoMedia::Bytes(_) => panic!("expected the URI form"),
        }
    }

    #[test]
    fn decode_errors_name_the_field_path() {
        // Round 23 (audit finding M2): a wrongly typed documented
        // field refuses the whole call, and the refusal now names
        // the field path in wire names, including the element index
        // for a list member, matching the payload key quality of the
        // Python layer's own refusals.
        let stub = Stub::start(|_| {
            stub_json(
                200,
                r#"{"places":[{"id":"ChIJ1","rating":4.5},{"id":"ChIJ2","rating":"high"}]}"#,
            )
        });
        let client = stub.client("k");
        let req = TextSearchRequest {
            text_query: "cafes".to_owned(),
            ..Default::default()
        };
        let err = block_on(client.text_search(&req, None)).unwrap_err();
        assert_eq!(err.kind(), "decode");
        assert_eq!(err.status_code(), Some(200));
        assert!(err.to_string().contains("places[1].rating"), "{err}");

        // A wrongly typed scalar field names its own path.
        let stub = Stub::start(|_| stub_json(200, r#"{"places":[{"id":"ChIJ1","priceLevel":3}]}"#));
        let client = stub.client("k");
        let err = block_on(client.text_search(&req, None)).unwrap_err();
        assert!(err.to_string().contains("places[0].priceLevel"), "{err}");

        // A failure at the response root keeps the bare serde
        // message rather than a path prefix naming nothing.
        let stub = Stub::start(|_| stub_json(200, r#"["not","an","object"]"#));
        let client = stub.client("k");
        let err = block_on(client.text_search(&req, None)).unwrap_err();
        assert_eq!(err.kind(), "decode");
        assert!(!err.to_string().contains(".: "), "{err}");
    }

    /// The decode detail the parse itself produces for a refusing
    /// body, computed the way `decode_typed` computed it before
    /// the Round 29 fast refusal. The refusal must match this
    /// reference word for word on every shape it takes over.
    fn slow_decode_detail(body: &str) -> String {
        let mut deserializer = serde_json::Deserializer::from_str(body);
        let result: Result<SearchResponse, _> = serde_path_to_error::deserialize(&mut deserializer);
        let err = match result {
            Ok(_) => panic!("the battery bodies all refuse"),
            Err(err) => err,
        };
        let path = err.path().to_string();
        let inner = err.into_inner();
        if path == "." || path == "?" {
            inner.to_string()
        } else if let Some(parent) = path.strip_suffix(".?") {
            format!("{parent}: {inner}")
        } else {
            format!("{path}: {inner}")
        }
    }

    #[test]
    fn fast_refusal_matches_the_parse_word_for_word() {
        // Round 29, Finding 1: past the size bound, a body whose
        // nesting trips the parser recursion limit is refused from
        // the structural walk. The refusal is the parse's own
        // refusal (same detail, same status, same kind) produced
        // without paying the parse's failure unwind.
        let pad = "y".repeat(300_000);
        let bodies = [
            // A large scalar ahead of the deep value, the shape
            // whose unwind the round priced.
            format!(
                "{{\"sibling\": \"{pad}\", \"deep\": {}}}",
                nested_arrays(200)
            ),
            // The deep value under a modelled element's unknown
            // key, with the bulk of the body after the failure.
            format!(
                "{{\"places\": [{{\"id\": \"abc\", \"unknownDeep\": {}}}], \"tail\": \"{pad}\"}}",
                nested_arrays(200)
            ),
            // The same failure spread over lines: the line and
            // column arithmetic must follow the body.
            format!(
                "{{\n  \"sibling\": \"{pad}\",\n  \"deep\": {}\n}}",
                nested_arrays(200)
            ),
        ];
        for body in &bodies {
            assert!(body.len() > crate::errors::PARSE_PREFLIGHT_MIN_BYTES);
            let err = decode_typed::<SearchResponse>(body, 200).expect_err("the body refuses");
            assert_eq!(err.kind(), "decode");
            assert_eq!(err.status_code(), Some(200));
            let Error::Decode { detail, .. } = &err else {
                panic!("expected a decode error, got {err:?}");
            };
            assert_eq!(detail, &slow_decode_detail(body));
        }
    }

    #[test]
    fn large_low_bracket_body_keeps_the_parse_word() {
        // Round 29 landing repair: past the size bound, a body
        // whose bracket census stays below the depth limit skips
        // the preflight walk entirely and the parse reports its
        // own failures, exactly as it did before the preflight
        // existed. The refusal detail is the slow path's, computed
        // here from the parser, and no recursion text appears: the
        // body cannot trip, whatever its size.
        let pad = "y".repeat(300_000);
        let body = format!(
            "{{\"places\": [{{\"id\": \"abc\", \"rating\": \"high\", \"big\": \"{pad}\"}}]}}"
        );
        assert!(body.len() > crate::errors::PARSE_PREFLIGHT_MIN_BYTES);
        let err = decode_typed::<SearchResponse>(&body, 200).expect_err("the body refuses");
        assert_eq!(err.kind(), "decode");
        assert_eq!(err.status_code(), Some(200));
        let Error::Decode { detail, .. } = &err else {
            panic!("expected a decode error, got {err:?}");
        };
        assert_eq!(detail, &slow_decode_detail(&body));
        assert!(!detail.contains("recursion"), "{detail}");
    }

    #[test]
    fn fast_refusal_leaves_other_shapes_to_the_parse() {
        // A root array is not a response object: its shallow type
        // failure is the parse's to report, even past the bound
        // with tripping depth inside it.
        let body = format!("[\"{}\", {}]", "y".repeat(300_000), nested_arrays(200));
        let err = decode_typed::<SearchResponse>(&body, 200).expect_err("the body refuses");
        let text = err.to_string();
        assert!(text.contains("invalid type: sequence"), "{text}");
        // A large well formed body with deep but legal nesting
        // decodes: the walk clears it and the parse runs.
        let body = format!(
            "{{\"places\": [{{\"id\": \"abc\", \"deep\": {}}}], \"tail\": \"{}\"}}",
            nested_arrays(100),
            "y".repeat(300_000)
        );
        let value = decode_typed::<SearchResponse>(&body, 200).expect("the body decodes");
        assert_eq!(value.places.len(), 1);
        assert_eq!(value.places[0].id.as_str(), "abc");
    }

    #[test]
    fn over_cap_error_body_reports_the_cap_not_a_size() {
        // Round 23: bodies of 266301 and 1000061 bytes both used to
        // be reported as an error body of 262144 bytes, the capped
        // read length dressed as the size. The error now states the
        // read stopped at the cap. A body of exactly the cap is not
        // capped and keeps the size form.
        let req = TextSearchRequest {
            text_query: "cafes".to_owned(),
            ..Default::default()
        };
        for size in [266_301usize, 1_000_061] {
            let body = "x".repeat(size);
            let stub = Stub::start(move |_| stub_json(500, &body));
            let client = stub.client("k");
            let err = block_on(client.text_search(&req, None)).unwrap_err();
            let text = err.to_string();
            assert!(text.contains("stopped at the 262144 byte cap"), "{text}");
            assert!(!text.contains("error body of 262144 bytes"), "{text}");
        }
        let body = "x".repeat(262_144);
        let stub = Stub::start(move |_| stub_json(500, &body));
        let client = stub.client("k");
        let err = block_on(client.text_search(&req, None)).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("error body of 262144 bytes"), "{text}");
    }

    #[test]
    fn photo_transport_errors_never_carry_the_api_key() {
        // R4-07: the photo URL embeds the key as a query parameter, so
        // a transport failure against a dead endpoint must not surface
        // the key in the error text.
        let client = Client::builder("SECRET-KEY-123")
            .base_url("http://127.0.0.1:9/v1")
            .build()
            .unwrap();
        let err = block_on(client.place_photo("places/ChIJ/photos/ref", Some(100), None, false))
            .unwrap_err();
        assert_eq!(err.kind(), "network");
        assert!(
            !err.to_string().contains("SECRET-KEY-123"),
            "error leaked the key: {err}"
        );
    }

    #[test]
    fn failed_body_read_on_a_success_status_keeps_the_status() {
        // R4-10: headers arrive with a 200 and a promised length, then
        // the connection drops mid body. The error is a decode error
        // whose status_code is the HTTP status, as data.
        let stub = Stub::start(|_| {
            StubResponse {
            status: 200,
            content_type: None,
            headers: Vec::new(),
            body: Vec::new(),
            raw: Some(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 100\r\nconnection: close\r\n\r\n{\"places\":"
                    .to_vec(),
            ),
            split_write_at: None,
        }
        });
        let client = stub.client("k");
        let req = TextSearchRequest {
            text_query: "cafes".to_owned(),
            ..Default::default()
        };
        let err = block_on(client.text_search(&req, None)).unwrap_err();
        assert_eq!(err.kind(), "decode");
        assert_eq!(err.status_code(), Some(200));
    }

    // Round 56 migration, family F2. The gzip composition on
    // the two client read paths, twinned from the driven rows
    // of tests/test_round31.py and tests/test_round41.py with
    // the cap boundary rows of tests/test_round25.py. The
    // header matching, the transport judgement and the bounded
    // decoder are pinned as units elsewhere in this module.
    // These tests serve gzipped bodies through the public
    // methods so the composition itself carries a native pin,
    // including the Round 41 breaking repair that a corrupt
    // gzip error body on a complete read reports unreadable.

    fn gzip_probe_req() -> TextSearchRequest {
        TextSearchRequest {
            text_query: "cafes".to_owned(),
            ..Default::default()
        }
    }

    fn stub_gzip_response(status: u16, encoding: &str, body: Vec<u8>) -> StubResponse {
        StubResponse {
            status,
            content_type: Some("application/json".to_owned()),
            headers: vec![("content-encoding".to_owned(), encoding.to_owned())],
            body,
            raw: None,
            split_write_at: None,
        }
    }

    const GZIP_QUOTA_BODY: &str = concat!(
        "{\"error\": {\"code\": 429, \"message\": \"quota probe\", ",
        "\"status\": \"RESOURCE_EXHAUSTED\", \"details\": [",
        "{\"@type\": \"type.googleapis.com/google.rpc.DebugInfo\", ",
        "\"detail\": \"dbg\"}, ",
        "{\"@type\": \"type.googleapis.com/google.rpc.RetryInfo\", ",
        "\"retryDelay\": \"1s\"}]}}"
    );

    #[test]
    fn gzip_variant_spellings_decode_on_the_error_path() {
        // The spellings hyper does not normalise away ride the
        // error path of a text search, and every one decodes so
        // the envelope classifies as itself.
        for spelling in ["GZip", "GZIP", "gzip, identity", "identity, gzip"] {
            let stub = Stub::start(move |_| {
                stub_gzip_response(400, spelling, gzipped(GZIP_QUOTA_BODY.as_bytes()))
            });
            let client = stub.client("k");
            let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
            assert_eq!(err.kind(), "rate_limit", "{spelling}");
            assert_eq!(
                err.google_status(),
                Some("RESOURCE_EXHAUSTED"),
                "{spelling}"
            );
        }
    }

    #[test]
    fn gzip_variant_spelling_decodes_on_the_success_status_path() {
        // The same envelope on an HTTP 200 rides the success
        // path and its envelope guard, and still classifies.
        let stub =
            Stub::start(|_| stub_gzip_response(200, "GZIP", gzipped(GZIP_QUOTA_BODY.as_bytes())));
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "rate_limit");
        assert_eq!(err.google_status(), Some("RESOURCE_EXHAUSTED"));
    }

    #[test]
    fn gzip_variant_token_list_decodes_a_success_body() {
        let stub =
            Stub::start(|_| stub_gzip_response(200, "gzip, identity", gzipped(b"{\"places\":[]}")));
        let client = stub.client("k");
        let (value, body, status) = block_on(client.text_search(&gzip_probe_req(), None)).unwrap();
        assert_eq!(status, 200);
        assert_eq!(value.places.len(), 0);
        // The raw body handed back is the decompressed text.
        assert_eq!(body, "{\"places\":[]}");
    }

    #[test]
    fn gzip_variant_spelling_decodes_the_photo_json_form() {
        let plain = "{\"name\":\"places/x/photos/y\",\"photoUri\":\"http://127.0.0.1/photo-uri\"}";
        let stub = Stub::start(move |_| stub_gzip_response(200, "GZip", gzipped(plain.as_bytes())));
        let client = stub.client("k");
        let (media, _body, _status) =
            block_on(client.place_photo("places/x/photos/y", Some(100), None, true)).unwrap();
        match media {
            PhotoMedia::Uri(media) => {
                assert_eq!(media.name, "places/x/photos/y");
                assert_eq!(media.photo_uri, "http://127.0.0.1/photo-uri");
            }
            PhotoMedia::Bytes(_) => panic!("expected the URI form"),
        }
    }

    #[test]
    fn gzip_twice_compressed_body_declared_once_stays_unseen() {
        // One decode is all the guard performs, so a body
        // compressed twice and declared once keeps its envelope
        // hidden under the exact spelling and the variant alike,
        // and the answer is the plain HTTP fallback for the
        // status.
        let twice = gzipped(&gzipped(GZIP_QUOTA_BODY.as_bytes()));
        for spelling in ["gzip", "GZip"] {
            let body = twice.clone();
            let stub = Stub::start(move |_| stub_gzip_response(400, spelling, body.clone()));
            let client = stub.client("k");
            let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
            assert_eq!(err.kind(), "invalid_request", "{spelling}");
            assert_eq!(err.google_status(), None, "{spelling}");
        }
    }

    #[test]
    fn gzip_duplicate_encoding_headers_follow_the_first_value() {
        // Duplicate Content-Encoding entries steer by the first
        // value. Variant first still decodes, because the
        // transport claim test reads the first value only and
        // the magic test agrees, and exact first decodes as the
        // plain transport claimed case.
        let stub = Stub::start(|_| StubResponse {
            status: 400,
            content_type: Some("application/json".to_owned()),
            headers: vec![
                ("content-encoding".to_owned(), "GZip".to_owned()),
                ("content-encoding".to_owned(), "gzip".to_owned()),
            ],
            body: gzipped(GZIP_QUOTA_BODY.as_bytes()),
            raw: None,
            split_write_at: None,
        });
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "rate_limit");
        let stub = Stub::start(|_| StubResponse {
            status: 400,
            content_type: Some("application/json".to_owned()),
            headers: vec![
                ("content-encoding".to_owned(), "gzip".to_owned()),
                ("content-encoding".to_owned(), "GZip".to_owned()),
            ],
            body: gzipped(GZIP_QUOTA_BODY.as_bytes()),
            raw: None,
            split_write_at: None,
        });
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "rate_limit");
        // The photo form under a variant first duplicate pair
        // decodes by the same steering.
        let plain = "{\"name\":\"places/x/photos/y\",\"photoUri\":\"http://127.0.0.1/photo-uri\"}";
        let stub = Stub::start(move |_| StubResponse {
            status: 200,
            content_type: Some("application/json".to_owned()),
            headers: vec![
                ("content-encoding".to_owned(), "GZip".to_owned()),
                ("content-encoding".to_owned(), "gzip".to_owned()),
            ],
            body: gzipped(plain.as_bytes()),
            raw: None,
            split_write_at: None,
        });
        let client = stub.client("k");
        let (media, _body, _status) =
            block_on(client.place_photo("places/x/photos/y", Some(100), None, true)).unwrap();
        match media {
            PhotoMedia::Uri(media) => {
                assert_eq!(media.photo_uri, "http://127.0.0.1/photo-uri");
            }
            PhotoMedia::Bytes(_) => panic!("expected the URI form"),
        }
    }

    #[test]
    fn gzip_corrupt_body_on_a_complete_error_read_reports_unreadable() {
        // The Round 41 breaking repair. A corrupt gzip stream
        // whose raw read completes is an unreadable error body,
        // reported as itself with the HTTP fallback class, and
        // never as a capped read and never classified from an
        // envelope the stream failed to carry. The late failure
        // flips a byte at seventy percent of the compressed
        // length, and the early failure flips the first deflate
        // byte, mirroring the Python rows.
        let mut late = gzipped(GZIP_QUOTA_BODY.as_bytes());
        let at = late.len() * 7 / 10;
        late[at] ^= 0xFF;
        let mut early = gzipped(
            b"{\"error\": {\"code\": 429, \"message\": \"x\", \"status\": \"RESOURCE_EXHAUSTED\"}}",
        );
        early[10] ^= 0xFF;
        for (spelling, body) in [("GZip", late.clone()), ("gzip", late), ("GZip", early)] {
            let stub = Stub::start(move |_| stub_gzip_response(400, spelling, body.clone()));
            let client = stub.client("k");
            let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
            assert_eq!(err.kind(), "invalid_request", "{spelling}");
            assert_eq!(err.status_code(), Some(400), "{spelling}");
            assert_eq!(err.google_status(), None, "{spelling}");
            let text = err.to_string();
            assert!(text.contains("unreadable"), "{spelling} gave {text}");
            assert!(!text.contains("stopped at"), "{spelling} gave {text}");
            assert!(
                !text.contains("RESOURCE_EXHAUSTED"),
                "{spelling} gave {text}"
            );
        }
    }

    #[test]
    fn gzip_decompressed_past_the_error_cap_classifies_by_the_prefix() {
        // The decompressed form past the error body cap still
        // classifies, because the envelope head rides the
        // capped prefix through the recovery scan. The layout
        // mirrors the Python row, with the padding inside the
        // message, so the status string itself sits past the
        // cap and the classification follows the envelope code
        // the head carries.
        let plain = format!(
            "{{\"error\": {{\"code\": 429, \"message\": \"{}\", \"status\": \"RESOURCE_EXHAUSTED\"}}}}",
            "z".repeat(300_000)
        );
        let stub = Stub::start(move |_| stub_gzip_response(400, "GZip", gzipped(plain.as_bytes())));
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "rate_limit");
        assert!(err.retryable());
        assert_eq!(err.google_status(), None);
    }

    #[test]
    fn gzip_decompressed_exactly_at_the_error_cap_classifies_whole() {
        // The boundary row, written at the exact byte count.
        // A decompressed form of exactly the 262144 byte error
        // cap is not over the cap, and the whole envelope,
        // tail details included, is what classifies.
        let skeleton = concat!(
            "{\"error\": {\"code\": 429, \"message\": \"\", ",
            "\"status\": \"RESOURCE_EXHAUSTED\", \"details\": [",
            "{\"@type\": \"type.googleapis.com/google.rpc.QuotaFailure\", ",
            "\"violations\": [{\"quotaMetric\": \"m\"}]}]}}"
        );
        let pad = 262_144 - skeleton.len();
        let plain = format!(
            "{{\"error\": {{\"code\": 429, \"message\": \"{}\", \"status\": \"RESOURCE_EXHAUSTED\", \"details\": [{{\"@type\": \"type.googleapis.com/google.rpc.QuotaFailure\", \"violations\": [{{\"quotaMetric\": \"m\"}}]}}]}}}}",
            "z".repeat(pad)
        );
        assert_eq!(plain.len(), 262_144);
        let stub = Stub::start(move |_| stub_gzip_response(400, "GZip", gzipped(plain.as_bytes())));
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "rate_limit");
        assert_eq!(err.google_status(), Some("RESOURCE_EXHAUSTED"));
        assert_eq!(err.error_code(), Some(429));
        // The wholeness evidence is the tail. The violations
        // sit in the details array behind the padded message,
        // so the view can only answer if every byte up to the
        // cap boundary survived the read.
        assert_eq!(
            err.quota_violations(),
            vec![serde_json::json!({"quotaMetric": "m"})]
        );
    }

    #[test]
    fn gzip_body_decompressing_past_the_cap_recovers_the_status() {
        // The Round 25 row itself, twinned from
        // test_gzip_body_decompressing_past_the_cap_classifies
        // in tests/test_round25.py with the wire body built as
        // the Python envelope helper builds it. The padding
        // sits inside a DebugInfo detail behind the status
        // string, so the status stands inside the decompressed
        // cap while the body runs far past it, and the
        // recovered status is the classification the row pins.
        let plain = format!(
            "{{\"error\": {{\"code\": 429, \"message\": \"Quota exceeded for this key\", \"status\": \"RESOURCE_EXHAUSTED\", \"details\": [{{\"@type\": \"type.googleapis.com/google.rpc.DebugInfo\", \"detail\": \"{}\"}}]}}}}",
            "z".repeat(300_000)
        );
        let stub = Stub::start(move |_| stub_gzip_response(400, "gzip", gzipped(plain.as_bytes())));
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "rate_limit");
        assert_eq!(err.google_status(), Some("RESOURCE_EXHAUSTED"));
        assert_eq!(err.error_code(), Some(429));
    }

    #[test]
    fn gzip_plain_body_at_exactly_the_error_cap_reads_whole() {
        // The strict side of the cap boundary, driven on a
        // non envelope body (Round 56 red team Minor 1). At
        // exactly the cap the whole and over cap outcomes of
        // the decode carry the same bytes and differ only in
        // the capped flag, and that flag reaches the built
        // error only through the non envelope message, so no
        // envelope row can see a strict misjudgement of it.
        // A gzipped plain text body decompressing to exactly
        // 262144 bytes reads as the whole body it is.
        let plain = vec![b'x'; 262_144];
        let stub = Stub::start(move |_| stub_gzip_response(400, "GZip", gzipped(&plain)));
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "invalid_request");
        assert_eq!(err.status_code(), Some(400));
        assert_eq!(err.google_status(), None);
        let text = err.to_string();
        assert!(
            text.contains("error body of 262144 bytes, not a Places error envelope"),
            "{text}"
        );
        assert!(!text.contains("stopped at"), "{text}");
    }

    #[test]
    fn gzip_plain_body_one_byte_past_the_error_cap_reads_capped() {
        // The lax side of the same boundary (Round 56 red
        // team Minor 2). One byte past the cap the
        // decompressed form is over the cap and the capped
        // reading is owed, and the non envelope message is
        // the driven surface where that reading speaks. A
        // judge firing one byte late hands this body back
        // whole at 262145 bytes, and the wording gives the
        // swap away.
        let plain = vec![b'x'; 262_145];
        let stub = Stub::start(move |_| stub_gzip_response(400, "GZip", gzipped(&plain)));
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "invalid_request");
        assert_eq!(err.status_code(), Some(400));
        assert_eq!(err.google_status(), None);
        let text = err.to_string();
        assert!(
            text.contains("error body read stopped at the 262144 byte cap"),
            "{text}"
        );
        assert!(!text.contains("error body of 262145 bytes"), "{text}");
    }

    #[test]
    fn gzip_success_body_at_exactly_the_response_cap_reads_whole() {
        // The success path half of the boundary (Round 56
        // red team delta Minor 1). The core side decode on
        // the success path judges the decompressed form
        // against the configured response cap, and a form of
        // exactly the cap is whole, not over it. The case
        // variant spelling leaves the body to the core
        // decode, because the transport honours only the
        // exact lowercase token. A strict misjudgement at
        // this call site refuses the body with the exceeded
        // maximum wording.
        let cap = 2048usize;
        let mut plain = b"{\"places\":[]}".to_vec();
        plain.resize(cap, b' ');
        let expected = String::from_utf8(plain.clone()).unwrap();
        let stub = Stub::start(move |_| stub_gzip_response(200, "GZip", gzipped(&plain)));
        let client = Client::builder("k")
            .base_url(format!("{}/v1", stub.base_url))
            .max_response_bytes(cap)
            .build()
            .unwrap();
        let (value, body, status) = block_on(client.text_search(&gzip_probe_req(), None)).unwrap();
        assert_eq!(status, 200);
        assert_eq!(value.places.len(), 0);
        assert_eq!(body.len(), cap);
        // The raw body handed back is the decompressed text,
        // which proves the core decode ran on this path.
        assert_eq!(body, expected);
    }

    #[test]
    fn gzip_success_body_one_byte_past_the_response_cap_is_refused() {
        // The mirror of the at cap row above (Round 56 red
        // team delta 2 Minor 1). The core side decode on the
        // success path judges the decompressed form against
        // the configured response cap, and a form one byte
        // past it is refused with the exceeded maximum
        // wording. Widening the bound handed to the judge at
        // this one call site by a byte accepts the body whole
        // instead, a wiring slip the pins on the shared judge
        // cannot see because they move the judge itself and
        // the driven lax row sits on the error path.
        let cap = 2048usize;
        let mut plain = b"{\"places\":[]}".to_vec();
        plain.resize(cap + 1, b' ');
        let stub = Stub::start(move |_| stub_gzip_response(200, "GZip", gzipped(&plain)));
        let client = Client::builder("k")
            .base_url(format!("{}/v1", stub.base_url))
            .max_response_bytes(cap)
            .build()
            .unwrap();
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "decode");
        assert_eq!(err.status_code(), Some(200));
        let text = err.to_string();
        assert!(
            text.contains("response body exceeded the maximum of 2048 bytes"),
            "{text}"
        );
    }

    #[test]
    fn plain_success_body_at_exactly_the_response_cap_reads_whole() {
        // The raw leg of the success boundary (Round 56 red
        // team delta Minor 2). The capped read serving the
        // success and photo paths aborts only past the cap,
        // so a raw body totalling exactly the configured cap
        // completes whole. A strict misjudgement in that read
        // refuses it with the same exceeded maximum wording
        // the decompressed leg gives.
        let cap = 2048usize;
        let mut raw_body = b"{\"places\":[]}".to_vec();
        raw_body.resize(cap, b' ');
        let body_text = String::from_utf8(raw_body).unwrap();
        let served = body_text.clone();
        let stub = Stub::start(move |_| stub_json(200, &served));
        let client = Client::builder("k")
            .base_url(format!("{}/v1", stub.base_url))
            .max_response_bytes(cap)
            .build()
            .unwrap();
        let (value, body, status) = block_on(client.text_search(&gzip_probe_req(), None)).unwrap();
        assert_eq!(status, 200);
        assert_eq!(value.places.len(), 0);
        assert_eq!(body.len(), cap);
        assert_eq!(body, body_text);
    }

    #[test]
    fn plain_success_body_one_byte_past_the_response_cap_is_refused() {
        // The mirror of the raw at cap row above (Round 56
        // repair pass 3 completeness sweep). The capped read
        // serving the success and photo paths aborts as soon
        // as the running total passes the cap, so a raw body
        // one byte past the configured cap is refused with
        // the exceeded maximum wording. A judge that fires a
        // byte late, or a bound handed to the read a byte
        // wide, accepts the body whole instead.
        let cap = 2048usize;
        let mut raw_body = b"{\"places\":[]}".to_vec();
        raw_body.resize(cap + 1, b' ');
        let body_text = String::from_utf8(raw_body).unwrap();
        let stub = Stub::start(move |_| stub_json(200, &body_text));
        let client = Client::builder("k")
            .base_url(format!("{}/v1", stub.base_url))
            .max_response_bytes(cap)
            .build()
            .unwrap();
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "decode");
        assert_eq!(err.status_code(), Some(200));
        let text = err.to_string();
        assert!(
            text.contains("response body exceeded the maximum of 2048 bytes"),
            "{text}"
        );
    }

    #[test]
    fn raw_error_body_filling_the_cap_at_a_flush_boundary_reads_capped() {
        // The raw leg of the error boundary (Round 56 red
        // team delta Minor 3). The read fills the cap exactly
        // at a flush boundary, so only the probe that asks
        // the stream for more past an exact fill (Round 23)
        // can tell the body kept going. The stub answers
        // through the split write harness, the first flush
        // carrying exactly 262144 body bytes and the second
        // 100 more. With the probe gone the same wire body
        // reads as a whole body of 262144 bytes, the false
        // report the probe was built to prevent.
        let head = "HTTP/1.1 400 Bad Request\r\ncontent-type: text/plain\r\ncontent-length: 262244\r\nconnection: close\r\n\r\n";
        let split = head.len() + 262_144;
        let mut wire = head.as_bytes().to_vec();
        wire.extend_from_slice(&[b'a'; 262_144]);
        wire.extend_from_slice(&[b'b'; 100]);
        let stub = Stub::start(move |_| StubResponse {
            status: 400,
            content_type: None,
            headers: Vec::new(),
            body: Vec::new(),
            raw: Some(wire.clone()),
            split_write_at: Some(split),
        });
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "invalid_request");
        assert_eq!(err.status_code(), Some(400));
        assert_eq!(err.google_status(), None);
        let text = err.to_string();
        assert!(
            text.contains(
                "error body read stopped at the 262144 byte cap, so the full size is unknown"
            ),
            "{text}"
        );
        assert!(!text.contains("error body of 262144 bytes"), "{text}");
    }

    #[test]
    fn raw_error_body_one_byte_past_the_cap_in_a_single_fill_reads_capped() {
        // The fill mechanism of the same cell (Round 56
        // red team delta 3 Minor 1). The flush boundary row
        // above pins the probe mechanism of the raw error
        // read, the loop that asks the stream for more past
        // an exact fill. This row pins the fill itself. A
        // raw body of exactly one byte past the cap arrives
        // in a single fill and its crossing chunk is cut by
        // the fill, so the read reports the cap and never
        // sizes the body. A fill widened by one byte takes
        // the same body whole instead, the buffer lands
        // past the cap so the probe is never admitted, and
        // the error claims a whole body of 262145 bytes.
        let body = "x".repeat(262_145);
        let stub = Stub::start(move |_| stub_json(400, &body));
        let client = stub.client("k");
        let err = block_on(client.text_search(&gzip_probe_req(), None)).unwrap_err();
        assert_eq!(err.kind(), "invalid_request");
        assert_eq!(err.status_code(), Some(400));
        assert_eq!(err.google_status(), None);
        let text = err.to_string();
        assert!(
            text.contains(
                "error body read stopped at the 262144 byte cap, so the full size is unknown"
            ),
            "{text}"
        );
        assert!(!text.contains("error body of 262145 bytes"), "{text}");
    }

    #[test]
    fn builder_proxy_validates_and_redacts_userinfo() {
        let builder =
            Client::builder("secret-key").proxy("http://alice:supersecret@127.0.0.1:8888");
        assert_eq!(
            builder.effective_proxy(),
            Some("http://alice:supersecret@127.0.0.1:8888")
        );
        let dbg = format!("{builder:?}");
        assert!(!dbg.contains("supersecret"), "{dbg}");
        assert!(!dbg.contains("secret-key"), "{dbg}");
        assert!(builder.build().is_ok());

        for bad in [
            "",
            "ftp://127.0.0.1:8080",
            "http://proxy.local#frag",
            " http://127.0.0.1:8080",
        ] {
            let err = Client::builder("secret-key")
                .proxy(bad)
                .build()
                .unwrap_err();
            assert_eq!(err.kind(), "config", "proxy {bad:?}");
        }
    }

    #[test]
    fn request_meta_extracts_request_id_on_success_and_error() {
        let stub = Stub::start(|req| {
            let mut resp = if req.path.contains("missing") {
                stub_json(
                    404,
                    r#"{"error":{"code":404,"message":"missing","status":"NOT_FOUND"}}"#,
                )
            } else {
                stub_json(
                    200,
                    r#"{"id":"p1","movedPlaceId":"p2","timeZone":{"id":"Australia/Sydney","version":"2026a"}}"#,
                )
            };
            resp.headers
                .push(("x-goog-request-id".to_owned(), "req-abc-123".to_owned()));
            resp
        });
        let client = stub.client("test-key");
        let (place, _, status, meta) = block_on(client.place_details_with_options(
            "p1",
            None,
            None,
            None,
            None,
            Some(Duration::from_secs(5)),
        ))
        .unwrap();
        assert_eq!(status, 200);
        assert_eq!(meta.request_id.as_deref(), Some("req-abc-123"));
        assert_eq!(place.moved_place_id.as_str(), "p2");
        let tz = place.time_zone.as_ref().unwrap();
        assert_eq!(tz.id.as_str(), "Australia/Sydney");
        assert_eq!(tz.version.as_str(), "2026a");

        let err =
            block_on(client.place_details_with_options("missing", None, None, None, None, None))
                .unwrap_err();
        assert_eq!(err.request_id(), Some("req-abc-123"));
    }

    #[test]
    fn autocomplete_rejects_mixed_cities_collection_and_zero_timeout() {
        let client = Client::builder("test-key")
            .base_url("http://127.0.0.1:9")
            .build()
            .unwrap();
        let req = AutocompleteRequest {
            input: "Sydney".to_owned(),
            included_primary_types: Some(vec!["(cities)".to_owned(), "cafe".to_owned()]),
            ..Default::default()
        };
        let err = poll_once(client.autocomplete_with_options(&req, None, None))
            .expect("must reject locally")
            .unwrap_err();
        assert_eq!(err.kind(), "config");

        let ok_req = AutocompleteRequest {
            input: "Sydney".to_owned(),
            ..Default::default()
        };
        let err = poll_once(client.autocomplete_with_options(
            &ok_req,
            None,
            Some(Duration::from_secs(0)),
        ))
        .expect("must reject zero timeout locally")
        .unwrap_err();
        assert_eq!(err.kind(), "config");
    }
}
