//! Browser WebAssembly bindings over `placekit-core` (`default-features = false`).

use placekit_core::address::{
    city_resolutions, component_flags, district_resolution, first_long_text,
    postal_code_result, CityResolutions, ComponentData, PostalLocality,
};
use placekit_core::mask::{classify_field, infer_endpoint, mask_tier_for_paths, EndpointKind, FieldMask};
use serde::Serialize;
use wasm_bindgen::prelude::*;

#[derive(Serialize)]
struct FieldTierEntry {
    path: String,
    tier: &'static str,
}

#[derive(Serialize)]
struct MaskClassificationResult {
    valid: bool,
    error: Option<String>,
    endpoint: &'static str,
    canonical_header: String,
    billing_tier: &'static str,
    tier_rank: u8,
    per_field: Vec<FieldTierEntry>,
}

#[derive(Serialize)]
struct CityEntry {
    value: Option<String>,
    carrier: Option<&'static str>,
    confidence: &'static str,
    country_code: Option<String>,
    competing_value: Option<String>,
    competing_carrier: Option<&'static str>,
}

#[derive(Serialize)]
struct DistrictEntry {
    value: Option<String>,
    carrier: Option<&'static str>,
    confidence: &'static str,
}

#[derive(Serialize)]
struct PostalEntry {
    value: Option<String>,
    carrier: Option<&'static str>,
    status: &'static str,
    competing_value: Option<String>,
    competing_carrier: Option<&'static str>,
}

#[derive(Serialize)]
struct FlagsEntry {
    has_street_number: bool,
    has_route: bool,
    has_premise: bool,
    has_subpremise: bool,
    is_premise_level: bool,
    spans_multiple_routes: bool,
    has_no_street_level: bool,
}

#[derive(Serialize)]
struct AddressAnalysisResult {
    ok: bool,
    error: Option<String>,
    country_code: Option<String>,
    cities: Vec<CityEntry>,
    district: Option<DistrictEntry>,
    postal_code: Option<PostalEntry>,
    flags: Option<FlagsEntry>,
}

fn parse_endpoint(raw: &str) -> Option<EndpointKind> {
    match raw.trim() {
        "text_search" | "TextSearch" => Some(EndpointKind::TextSearch),
        "nearby_search" | "NearbySearch" => Some(EndpointKind::NearbySearch),
        "place_details" | "PlaceDetails" => Some(EndpointKind::PlaceDetails),
        "autocomplete" | "Autocomplete" => Some(EndpointKind::Autocomplete),
        _ => None,
    }
}

fn endpoint_label(kind: EndpointKind) -> &'static str {
    match kind {
        EndpointKind::TextSearch => "text_search",
        EndpointKind::NearbySearch => "nearby_search",
        EndpointKind::PlaceDetails => "place_details",
        EndpointKind::Autocomplete => "autocomplete",
    }
}

fn tier_rank(tier: placekit_core::BillingTier) -> u8 {
    match tier {
        placekit_core::BillingTier::IdsOnly => 0,
        placekit_core::BillingTier::Essentials => 1,
        placekit_core::BillingTier::Pro => 2,
        placekit_core::BillingTier::Enterprise => 3,
        placekit_core::BillingTier::EnterpriseAtmosphere => 4,
        placekit_core::BillingTier::Unknown => 5,
    }
}

fn classify_paths_internal(paths: Vec<String>, endpoint: Option<EndpointKind>) -> MaskClassificationResult {
    match FieldMask::new(paths) {
        Ok(mask) => {
            let resolved = endpoint.unwrap_or_else(|| infer_endpoint(mask.paths()));
            let highest = mask_tier_for_paths(mask.paths(), Some(resolved));
            let per_field = mask
                .paths()
                .iter()
                .map(|p| FieldTierEntry {
                    path: p.clone(),
                    tier: classify_field(p, resolved).as_str(),
                })
                .collect();
            MaskClassificationResult {
                valid: true,
                error: None,
                endpoint: endpoint_label(resolved),
                canonical_header: mask.header_value().to_owned(),
                billing_tier: highest.as_str(),
                tier_rank: tier_rank(highest),
                per_field,
            }
        }
        Err(err) => MaskClassificationResult {
            valid: false,
            error: Some(err.to_string()),
            endpoint: endpoint.map_or("auto", endpoint_label),
            canonical_header: String::new(),
            billing_tier: "unknown",
            tier_rank: 5,
            per_field: Vec::new(),
        },
    }
}

/// Classify comma-separated field paths for billing tier and validation.
#[wasm_bindgen]
pub fn classify_field_mask(paths_csv: &str, endpoint: &str) -> String {
    let paths: Vec<String> = paths_csv
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let res = classify_paths_internal(paths, parse_endpoint(endpoint));
    serde_json::to_string(&res).unwrap_or_else(|e| format!(r#"{{"valid":false,"error":"{e}"}}"#))
}

/// Inspect a built-in named preset (`search_ids_only`..`details_atmosphere`).
#[wasm_bindgen]
pub fn preset_mask(preset_name: &str) -> String {
    let (mask, ep): (&'static FieldMask, EndpointKind) = match preset_name.trim() {
        "search_ids_only" => (FieldMask::search_ids_only(), EndpointKind::TextSearch),
        "search_essentials" => (FieldMask::search_essentials(), EndpointKind::TextSearch),
        "search_pro" => (FieldMask::search_pro(), EndpointKind::TextSearch),
        "search_enterprise" => (FieldMask::search_enterprise(), EndpointKind::TextSearch),
        "search_atmosphere" => (FieldMask::search_atmosphere(), EndpointKind::TextSearch),
        "details_ids_only" => (FieldMask::details_ids_only(), EndpointKind::PlaceDetails),
        "details_essentials" => (FieldMask::details_essentials(), EndpointKind::PlaceDetails),
        "details_pro" => (FieldMask::details_pro(), EndpointKind::PlaceDetails),
        "details_enterprise" => (FieldMask::details_enterprise(), EndpointKind::PlaceDetails),
        "details_atmosphere" => (FieldMask::details_atmosphere(), EndpointKind::PlaceDetails),
        other => {
            let err = MaskClassificationResult {
                valid: false,
                error: Some(format!("unknown preset: {other}")),
                endpoint: "auto",
                canonical_header: String::new(),
                billing_tier: "unknown",
                tier_rank: 5,
                per_field: Vec::new(),
            };
            return serde_json::to_string(&err).unwrap_or_default();
        }
    };
    let res = classify_paths_internal(mask.paths().to_vec(), Some(ep));
    serde_json::to_string(&res).unwrap_or_default()
}

fn opt_str_bytes(bytes: Option<Vec<u8>>) -> Option<String> {
    bytes.map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Analyze a Google Places API (New) JSON object using `placekit_core::address`.
#[wasm_bindgen]
pub fn analyze_address_json(place_json: &str) -> String {
    let parsed: serde_json::Value = match serde_json::from_str(place_json) {
        Ok(v) => v,
        Err(err) => {
            let out = AddressAnalysisResult {
                ok: false,
                error: Some(format!("Invalid JSON: {err}")),
                country_code: None,
                cities: Vec::new(),
                district: None,
                postal_code: None,
                flags: None,
            };
            return serde_json::to_string(&out).unwrap_or_default();
        }
    };

    let Some(obj) = parsed.as_object() else {
        let out = AddressAnalysisResult {
            ok: false,
            error: Some("Input must be a JSON object matching Place fields".to_owned()),
            country_code: None,
            cities: Vec::new(),
            district: None,
            postal_code: None,
            flags: None,
        };
        return serde_json::to_string(&out).unwrap_or_default();
    };

    let mut components: Vec<ComponentData> = Vec::new();
    let mut country_from_component: Option<Vec<u8>> = None;
    let mut postal_code_from_component: Option<Vec<u8>> = None;

    if let Some(arr) = obj.get("addressComponents").and_then(|v| v.as_array()) {
        for item in arr {
            let Some(c) = item.as_object() else { continue };
            let long_text = c
                .get("longText")
                .and_then(|v| v.as_str())
                .map(|s| s.as_bytes().to_vec());
            let short_text = c
                .get("shortText")
                .and_then(|v| v.as_str())
                .map(|s| s.as_bytes().to_vec());
            let types: Vec<Option<Vec<u8>>> = c
                .get("types")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|t| t.as_str().map(|s| s.as_bytes().to_vec()))
                        .collect()
                })
                .unwrap_or_default();
            let is_country = types.iter().any(|t| t.as_deref() == Some(b"country"));
            let is_postal = types.iter().any(|t| t.as_deref() == Some(b"postal_code"));
            if is_country && country_from_component.is_none() {
                country_from_component = short_text.clone().or_else(|| long_text.clone());
            }
            if is_postal && postal_code_from_component.is_none() {
                postal_code_from_component = long_text.clone().or_else(|| short_text.clone());
            }
            components.push(ComponentData {
                long_text,
                short_text,
                types,
            });
        }
    }

    let postal_obj = obj.get("postalAddress").and_then(|v| v.as_object());
    let postal_country = postal_obj
        .and_then(|p| p.get("regionCode"))
        .and_then(|v| v.as_str())
        .map(|s| s.as_bytes().to_vec());
    let postal_locality_val = postal_obj
        .and_then(|p| p.get("locality"))
        .and_then(|v| v.as_str())
        .map(|s| s.as_bytes().to_vec());
    let postal_code_val = postal_obj
        .and_then(|p| p.get("postalCode"))
        .and_then(|v| v.as_str())
        .map(|s| s.as_bytes().to_vec());

    let country_bytes = country_from_component.or(postal_country);
    let country_ref = country_bytes.as_deref();

    let city_list = match city_resolutions(&components, country_ref, &PostalLocality::Unread) {
        CityResolutions::Done(v) => v,
        CityResolutions::NeedsPostalLocality => match city_resolutions(
            &components,
            country_ref,
            &PostalLocality::Read(postal_locality_val),
        ) {
            CityResolutions::Done(v) => v,
            CityResolutions::NeedsPostalLocality => Vec::new(),
        },
    };

    let cities = city_list
        .into_iter()
        .map(|c| CityEntry {
            value: opt_str_bytes(c.value),
            carrier: c.carrier,
            confidence: c.confidence,
            country_code: opt_str_bytes(c.country_code),
            competing_value: opt_str_bytes(c.competing_value),
            competing_carrier: c.competing_carrier,
        })
        .collect();

    let dist = district_resolution(&components, country_ref);
    let comp_postal = postal_code_from_component
        .or_else(|| first_long_text(&components, b"postal_code"));
    let postal = postal_code_result(country_bytes.clone(), comp_postal, postal_code_val);
    let fl = component_flags(&components);

    let out = AddressAnalysisResult {
        ok: true,
        error: None,
        country_code: opt_str_bytes(country_bytes),
        cities,
        district: Some(DistrictEntry {
            value: opt_str_bytes(dist.value),
            carrier: dist.carrier,
            confidence: dist.confidence,
        }),
        postal_code: Some(PostalEntry {
            value: opt_str_bytes(postal.value),
            carrier: postal.carrier,
            status: postal.status,
            competing_value: opt_str_bytes(postal.competing_value),
            competing_carrier: postal.competing_carrier,
        }),
        flags: Some(FlagsEntry {
            has_street_number: fl.has_street_number,
            has_route: fl.has_route,
            has_premise: fl.has_premise,
            has_subpremise: fl.has_subpremise,
            is_premise_level: fl.is_premise_level,
            spans_multiple_routes: fl.spans_multiple_routes,
            has_no_street_level: fl.has_no_street_level,
        }),
    };
    serde_json::to_string(&out).unwrap_or_default()
}
