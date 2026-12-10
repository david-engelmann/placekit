//! Field masks, a first-class part of the Places API (New) protocol.
//!
//! Every billable response field must be requested through the
//! `X-Goog-FieldMask` header. [`FieldMask`] validates paths once and renders
//! the header value, and ships curated defaults per endpoint so callers who
//! do not care still get sensible, non-surprising responses.
//!
//! A signpost for a Rust reader. [`FieldMask`] is the surface a
//! Rust consumer uses. The free helper functions in this module
//! operate on the byte form of paths because they serve the
//! Python binding's construction checks, and they are binding
//! plumbing rather than part of the intended Rust surface.

use crate::errors::Error;
use reqwest::header::HeaderValue;

/// Google Places API (New) billing SKU tier for a field mask.
///
/// A request is billed at the highest SKU tier among the fields
/// requested in `X-Goog-FieldMask`. Ordered from lowest cost
/// (`IdsOnly`) to highest (`EnterpriseAtmosphere`), with `Unknown`
/// last so any unrecognized path flags the mask instead of claiming a
/// cheaper tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BillingTier {
    IdsOnly,
    Essentials,
    Pro,
    Enterprise,
    EnterpriseAtmosphere,
    Unknown,
}

impl BillingTier {
    /// Machine-readable tier identifier shared with the Python API.
    pub const fn as_str(self) -> &'static str {
        match self {
            BillingTier::IdsOnly => "ids_only",
            BillingTier::Essentials => "essentials",
            BillingTier::Pro => "pro",
            BillingTier::Enterprise => "enterprise",
            BillingTier::EnterpriseAtmosphere => "enterprise_atmosphere",
            BillingTier::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for BillingTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Endpoint context used when classifying field-mask billing tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndpointKind {
    PlaceDetails,
    TextSearch,
    NearbySearch,
    Autocomplete,
}

impl EndpointKind {
    /// Parse an endpoint identifier string (`"place_details"`,
    /// `"text_search"`, `"nearby_search"`, `"autocomplete"`).
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "place_details" => Some(Self::PlaceDetails),
            "text_search" => Some(Self::TextSearch),
            "nearby_search" => Some(Self::NearbySearch),
            "autocomplete" => Some(Self::Autocomplete),
            _ => None,
        }
    }
}

/// Classify a single field-mask path under the Places API (New) SKU rules.
///
/// Sub-paths (such as `places.displayName.text` or
/// `currentOpeningHours.openNow`) inherit the SKU tier of their root Place
/// field.
pub fn classify_field(path: &str, endpoint: EndpointKind) -> BillingTier {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return BillingTier::Unknown;
    }
    if matches!(endpoint, EndpointKind::Autocomplete) {
        let root = trimmed.split('.').next().unwrap_or("");
        if root == "suggestions" {
            return BillingTier::Essentials;
        }
        return BillingTier::Unknown;
    }
    // Search responses can carry top-level envelope fields alongside
    // `places.*`.
    let root_top = trimmed.split('.').next().unwrap_or("");
    if matches!(
        endpoint,
        EndpointKind::TextSearch | EndpointKind::NearbySearch
    ) {
        if root_top == "nextPageToken" {
            return if matches!(endpoint, EndpointKind::TextSearch) {
                BillingTier::IdsOnly
            } else {
                BillingTier::Unknown
            };
        }
        if root_top == "searchUri" {
            return BillingTier::IdsOnly;
        }
        if root_top == "routingSummaries" {
            return BillingTier::EnterpriseAtmosphere;
        }
        if root_top == "contextualContents" {
            return BillingTier::EnterpriseAtmosphere;
        }
    }
    let field_path = match endpoint {
        EndpointKind::TextSearch | EndpointKind::NearbySearch => {
            if let Some(rest) = trimmed.strip_prefix("places.") {
                rest
            } else if trimmed == "places" {
                return BillingTier::EnterpriseAtmosphere;
            } else {
                return BillingTier::Unknown;
            }
        }
        EndpointKind::PlaceDetails => trimmed.strip_prefix("places.").unwrap_or(trimmed),
        EndpointKind::Autocomplete => unreachable!(),
    };
    let field = field_path.split('.').next().unwrap_or("");
    let details_tier = match field {
        // Place Details Essentials (IDs Only)
        "id" | "name" | "movedPlace" | "movedPlaceId" | "attributions" | "consumerAlert" => {
            BillingTier::IdsOnly
        }
        // Photos: IDs Only on Place Details, Pro on Text Search and Nearby Search
        "photos" => match endpoint {
            EndpointKind::PlaceDetails => BillingTier::IdsOnly,
            EndpointKind::TextSearch | EndpointKind::NearbySearch => BillingTier::Pro,
            EndpointKind::Autocomplete => BillingTier::Unknown,
        },
        // Place Details Essentials (Pro on Text Search & Nearby Search)
        "addressComponents"
        | "addressDescriptor"
        | "adrFormatAddress"
        | "formattedAddress"
        | "location"
        | "plusCode"
        | "postalAddress"
        | "shortFormattedAddress"
        | "types"
        | "viewport" => BillingTier::Essentials,
        // Pro across all three endpoints
        "accessibilityOptions"
        | "businessStatus"
        | "containingPlaces"
        | "displayName"
        | "entrances"
        | "googleMapsLinks"
        | "googleMapsTypeLabel"
        | "googleMapsUri"
        | "iconBackgroundColor"
        | "iconMaskBaseUri"
        | "navigationPoints"
        | "openingDate"
        | "primaryType"
        | "primaryTypeDisplayName"
        | "pureServiceAreaBusiness"
        | "subDestinations"
        | "timeZone"
        | "utcOffsetMinutes" => BillingTier::Pro,
        // Enterprise across all three endpoints
        "currentOpeningHours"
        | "currentSecondaryOpeningHours"
        | "internationalPhoneNumber"
        | "nationalPhoneNumber"
        | "priceLevel"
        | "priceRange"
        | "rating"
        | "regularOpeningHours"
        | "regularSecondaryOpeningHours"
        | "transitStation"
        | "userRatingCount"
        | "websiteUri" => BillingTier::Enterprise,
        // Enterprise + Atmosphere across all three endpoints
        "allowsDogs"
        | "curbsidePickup"
        | "delivery"
        | "dineIn"
        | "editorialSummary"
        | "evChargeAmenitySummary"
        | "evChargeOptions"
        | "fuelOptions"
        | "generativeSummary"
        | "goodForChildren"
        | "goodForGroups"
        | "goodForWatchingSports"
        | "liveMusic"
        | "menuForChildren"
        | "neighborhoodSummary"
        | "outdoorSeating"
        | "parkingOptions"
        | "paymentOptions"
        | "reservable"
        | "restroom"
        | "reviewSummary"
        | "reviews"
        | "routingSummaries"
        | "servesBeer"
        | "servesBreakfast"
        | "servesBrunch"
        | "servesCocktails"
        | "servesCoffee"
        | "servesDessert"
        | "servesDinner"
        | "servesLunch"
        | "servesVegetarianFood"
        | "servesWine"
        | "takeout" => BillingTier::EnterpriseAtmosphere,
        _ => BillingTier::Unknown,
    };
    match endpoint {
        EndpointKind::PlaceDetails => details_tier,
        EndpointKind::TextSearch => match details_tier {
            BillingTier::Essentials => BillingTier::Pro,
            other => other,
        },
        EndpointKind::NearbySearch => match details_tier {
            BillingTier::IdsOnly | BillingTier::Essentials => BillingTier::Pro,
            other => other,
        },
        EndpointKind::Autocomplete => BillingTier::Unknown,
    }
}

/// Infer the endpoint when `endpoint` is omitted: `TextSearch` when any
/// path uses a search prefix (`places.`, `nextPageToken`, `searchUri`,
/// `routingSummaries`, `contextualContents`), `Autocomplete` when any
/// path starts with `suggestions.`, otherwise `PlaceDetails`.
pub fn infer_endpoint<I, S>(paths: I) -> EndpointKind
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut saw_suggestions = false;
    for p in paths {
        let s = p.as_ref().trim();
        if s.starts_with("places.")
            || s == "places"
            || s == "nextPageToken"
            || s == "searchUri"
            || s.starts_with("routingSummaries")
            || s.starts_with("contextualContents")
        {
            return EndpointKind::TextSearch;
        }
        if s.starts_with("suggestions.") || s == "suggestions" {
            saw_suggestions = true;
        }
    }
    if saw_suggestions {
        EndpointKind::Autocomplete
    } else {
        EndpointKind::PlaceDetails
    }
}

/// Compute the effective billing tier for a collection of field paths.
///
/// The highest SKU tier among all paths wins. Returns [`BillingTier::Unknown`]
/// for an empty slice or if any path is unknown.
pub fn mask_tier_for_paths<I, S>(paths: I, endpoint: Option<EndpointKind>) -> BillingTier
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = paths.into_iter().map(|s| s.as_ref().to_owned()).collect();
    if items.is_empty() {
        return BillingTier::Unknown;
    }
    let resolved = endpoint.unwrap_or_else(|| infer_endpoint(&items));
    let mut highest = BillingTier::IdsOnly;
    for item in &items {
        let tier = classify_field(item, resolved);
        if tier > highest {
            highest = tier;
        }
    }
    highest
}

/// Upper bound on the number of paths in one mask (R4-11). The
/// largest curated preset, `details_atmosphere`, holds 72 paths. The bound exists so an unbounded caller supplied list
/// cannot build an unbounded header.
pub const MAX_MASK_PATHS: usize = 100;

/// Upper bound on the joined `X-Goog-FieldMask` header value, in
/// bytes (R4-11), comfortably above anything the curated defaults or
/// a realistic field list produce and below common header limits.
pub const MAX_MASK_HEADER_LEN: usize = 4096;

/// Whether one path matches the construction grammar the Python
/// `FieldMask` enforces when a mask is built, read over the byte
/// form the Python layer sends across (Round 54).
///
/// The grammar is the one the Python check has always applied. A
/// path is dot separated segments, and every segment is a camelCase
/// identifier of at least two characters, an ASCII letter followed
/// by ASCII letters and digits. The Python check reaches the same
/// verdict through its own reads, because its opening tests name
/// exactly the characters this grammar excludes. An empty path has
/// one empty segment, a path that begins or ends with whitespace
/// or carries a comma puts a character outside the segment alphabet
/// into some segment, and a wildcard is outside the alphabet too,
/// so the segment test alone decides every case. This grammar is
/// deliberately stricter than the call time grammar [`FieldMask::new`]
/// enforces on paths already built, where one character segments
/// and underscores pass. Construction is where semantic errors such
/// as snake_case names are refused locally, and the two rule sets
/// are not interchangeable.
pub fn valid_path(path: &[u8]) -> bool {
    if path.is_empty() {
        return false;
    }
    path.split(|byte| *byte == b'.').all(|segment| {
        segment.len() >= 2
            && segment[0].is_ascii_alphabetic()
            && segment.iter().all(|byte| byte.is_ascii_alphanumeric())
    })
}

/// The index of the first path that fails [`valid_path`], or
/// `None` when every path is valid (audit A50-149).
///
/// This is the construction verdict the Python `FieldMask`
/// performs, decided over the byte forms as sent in one pass,
/// so the Python layer crosses once for a run of plain string
/// paths instead of once per path. The verdict per path is
/// `valid_path` itself, in order, so the first invalid index
/// here names the path the per path crossings refused.
pub fn first_invalid_path(paths: &[Vec<u8>]) -> Option<usize> {
    paths.iter().position(|path| !valid_path(path))
}

/// The indices of the first occurrence of each distinct path, in
/// first seen order (Round 54).
///
/// This is the duplicate dropping the Python `FieldMask`
/// construction performs, decided over the byte forms as sent. The
/// Python layer stores its own caller objects at these indices, so
/// the mask keeps the first seen object for each distinct path the
/// way the Python dict pass it replaces always did.
pub fn unique_indices(paths: &[Vec<u8>]) -> Vec<usize> {
    let mut seen = std::collections::HashSet::new();
    let mut indices = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        if seen.insert(path.as_slice()) {
            indices.push(index);
        }
    }
    indices
}

/// The order that sorts keyed members the way the set door of the
/// Python `FieldMask.of` sorts them (Round 54).
///
/// Each key is the pair the Python sort key computes, a rank and a
/// byte form. String members carry rank 0 with their own bytes, so
/// they sort among themselves in string order (byte order over the
/// surrogatepass form is code point order), and every other member
/// carries rank 1 with the bytes of its safe repr, so it sorts
/// after the strings by that text and is refused by the constructor
/// afterwards. The sort is stable, so members whose keys compare
/// equal keep their materialised order, as they do under the
/// Python sort.
pub fn sorted_order(keys: &[(u8, Vec<u8>)]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by(|a, b| keys[*a].cmp(&keys[*b]));
    order
}

/// A validated set of field paths for one request.
///
/// The joined header value is computed once at construction and
/// carried beside the paths, so reading it on every call costs
/// no join (audit A50-038).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldMask {
    paths: Vec<String>,
    header: String,
    header_send: HeaderValue,
}

impl FieldMask {
    /// Build a mask from field paths such as `places.displayName`.
    ///
    /// The final rule set (R4-11), all enforced here, once: the list
    /// is non-empty and holds at most 100 paths; the joined header
    /// value is at most 4096 bytes; no path is duplicated (a mask
    /// is a set); every path is ASCII, contains no whitespace, comma or
    /// control character, and does not begin or end with whitespace;
    /// no dot separated segment of a path is empty; and no segment
    /// contains the wildcard `*`, which this grammar does not use: the
    /// curated defaults name every field explicitly, and accepting a
    /// wildcard would let one path silently widen a request to every
    /// billable field. The refusal covers the character anywhere in a
    /// segment, not only a segment that is exactly the wildcard,
    /// because a segment such as `places.*x` carries the same
    /// widening character the rule exists to exclude (audit round 2,
    /// A50-008). Anything else would corrupt or widen the
    /// `X-Goog-FieldMask` header the paths are joined into.
    pub fn new(paths: Vec<String>) -> Result<Self, Error> {
        if paths.is_empty() {
            return Err(Error::config("field mask must contain at least one path"));
        }
        if paths.len() > MAX_MASK_PATHS {
            return Err(Error::config(format!(
                "field mask holds at most {MAX_MASK_PATHS} paths, got {}",
                paths.len()
            )));
        }
        let mut seen = std::collections::HashSet::new();
        for path in &paths {
            let trimmed = path.trim();
            if trimmed.is_empty()
                || trimmed != path
                || path.contains(',')
                || !path.is_ascii()
                || path.chars().any(|c| c.is_whitespace())
                || path.chars().any(|c| c.is_control())
                || path
                    .split('.')
                    .any(|segment| segment.is_empty() || segment.contains('*'))
                || !seen.insert(path.clone())
            {
                return Err(Error::config(format!("invalid field mask path: {path:?}")));
            }
        }
        let header = paths.join(",");
        if header.len() > MAX_MASK_HEADER_LEN {
            return Err(Error::config(format!(
                "field mask header value exceeds {MAX_MASK_HEADER_LEN} bytes"
            )));
        }
        // The grammar above admits only visible ASCII, so the
        // joined value is always a sendable header value; building
        // it here, once, lets every request clone it instead of
        // revalidating the string per call (audit A50-212).
        let header_send = HeaderValue::from_str(&header)
            .map_err(|_| Error::config("field mask cannot be sent in an HTTP header"))?;
        Ok(Self {
            paths,
            header,
            header_send,
        })
    }

    /// Build a mask from borrowed paths, owned on the way in.
    ///
    /// The composition this serves is a curated default plus one
    /// field, where the default's [`paths`](Self::paths) chained
    /// with the extra path build the extended mask in one call and
    /// the owned constructor alone forced a manual rebuild of
    /// every string (audit A50-024). The same rule set as
    /// [`new`](Self::new) applies.
    pub fn from_paths<I, S>(paths: I) -> Result<Self, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::new(paths.into_iter().map(|p| p.as_ref().to_owned()).collect())
    }

    /// The value for the `X-Goog-FieldMask` header.
    pub fn header_value(&self) -> &str {
        &self.header
    }

    /// The header value in its sendable form, built once at
    /// construction from the same joined string [`header_value`]
    /// returns, so the two can never disagree (audit A50-212).
    ///
    /// [`header_value`]: Self::header_value
    pub fn header_send_value(&self) -> &HeaderValue {
        &self.header_send
    }

    /// The individual paths.
    pub fn paths(&self) -> &[String] {
        &self.paths
    }

    /// The billing SKU tier of this mask. When `endpoint` is `None`,
    /// the endpoint is inferred from the paths (`places.*` -> `TextSearch`,
    /// `suggestions.*` -> `Autocomplete`, otherwise `PlaceDetails`).
    pub fn billing_tier(&self, endpoint: Option<EndpointKind>) -> BillingTier {
        mask_tier_for_paths(&self.paths, endpoint)
    }

    fn from_static(paths: &[&str]) -> Self {
        let paths: Vec<String> = paths.iter().map(|s| (*s).to_owned()).collect();
        let header = paths.join(",");
        let header_send = HeaderValue::from_str(&header)
            .expect("curated field mask headers are valid header values");
        Self {
            paths,
            header,
            header_send,
        }
    }

    /// Cost-safe default mask for Text Search (`IDs Only` SKU):
    /// `places.id`, `places.name`, and `nextPageToken`.
    pub fn text_search_default() -> &'static Self {
        Self::search_ids_only()
    }

    /// `IDs Only` preset for Text Search (`places.id`, `places.name`, `nextPageToken`).
    pub fn search_ids_only() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(|| Self::from_static(&["places.id", "places.name", "nextPageToken"]))
    }

    /// `Essentials` preset for search (identity + address/location paths;
    /// note Text Search & Nearby Search bill address/location at `Pro`).
    pub fn search_essentials() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(|| {
            Self::from_static(&[
                "places.id",
                "places.name",
                "places.formattedAddress",
                "places.location",
                "places.types",
                "places.viewport",
                "nextPageToken",
            ])
        })
    }

    /// `Pro` preset for search: identity, display name, address, location,
    /// primary type, business status, photos, and pagination token.
    pub fn search_pro() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(|| {
            Self::from_static(&[
                "places.id",
                "places.name",
                "places.displayName",
                "places.formattedAddress",
                "places.location",
                "places.types",
                "places.primaryType",
                "places.businessStatus",
                "places.photos",
                "nextPageToken",
            ])
        })
    }

    /// `Enterprise` preset for search: adds rating, user rating count, and price level.
    pub fn search_enterprise() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(Self::text_search_enterprise_mask)
    }

    /// `Enterprise + Atmosphere` preset for search: adds reviews, editorial
    /// summary, and service/amenity indicators.
    pub fn search_atmosphere() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(|| {
            Self::from_static(&[
                "places.id",
                "places.name",
                "places.displayName",
                "places.formattedAddress",
                "places.location",
                "places.rating",
                "places.userRatingCount",
                "places.types",
                "places.primaryType",
                "places.priceLevel",
                "places.businessStatus",
                "places.photos",
                "places.reviews",
                "places.editorialSummary",
                "places.outdoorSeating",
                "places.reservable",
                "nextPageToken",
            ])
        })
    }

    fn text_search_enterprise_mask() -> Self {
        Self::from_static(&[
            "places.id",
            "places.name",
            "places.displayName",
            "places.formattedAddress",
            "places.location",
            "places.rating",
            "places.userRatingCount",
            "places.types",
            "places.primaryType",
            "places.priceLevel",
            "places.businessStatus",
            "places.photos",
            "nextPageToken",
        ])
    }

    /// Cost-safe default mask for Nearby Search (`places.id`, `places.name`).
    pub fn nearby_search_default() -> &'static Self {
        static DEFAULT: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        DEFAULT.get_or_init(|| Self::from_static(&["places.id", "places.name"]))
    }

    /// Cost-safe default mask for Place Details (`IDs Only` SKU): `id`, `name`.
    pub fn place_details_default() -> &'static Self {
        Self::details_ids_only()
    }

    /// `IDs Only` preset for Place Details (`id`, `name`).
    pub fn details_ids_only() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(|| Self::from_static(&["id", "name"]))
    }

    /// `Essentials` preset for Place Details: identity + structured address,
    /// coordinates, plus code, postal address, types, and viewport.
    pub fn details_essentials() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(|| {
            Self::from_static(&[
                "id",
                "name",
                "formattedAddress",
                "shortFormattedAddress",
                "location",
                "types",
                "addressComponents",
                "adrFormatAddress",
                "plusCode",
                "postalAddress",
                "viewport",
                "addressDescriptor",
            ])
        })
    }

    /// `Pro` preset for Place Details: `Essentials` plus display name,
    /// primary type, business status, Maps URIs, icons, time zone, UTC offset,
    /// and photos.
    pub fn details_pro() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(|| {
            Self::from_static(&[
                "id",
                "name",
                "displayName",
                "formattedAddress",
                "shortFormattedAddress",
                "location",
                "types",
                "primaryType",
                "primaryTypeDisplayName",
                "businessStatus",
                "photos",
                "googleMapsUri",
                "googleMapsLinks",
                "googleMapsTypeLabel",
                "iconMaskBaseUri",
                "iconBackgroundColor",
                "openingDate",
                "utcOffsetMinutes",
                "timeZone",
                "pureServiceAreaBusiness",
                "movedPlace",
                "movedPlaceId",
                "addressComponents",
                "adrFormatAddress",
                "plusCode",
                "postalAddress",
                "viewport",
                "attributions",
                "consumerAlert",
                "accessibilityOptions",
                "addressDescriptor",
            ])
        })
    }

    /// `Enterprise` preset for Place Details: `Pro` plus phone numbers,
    /// website URI, opening hours, rating, user rating count, and price info.
    pub fn details_enterprise() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(|| {
            Self::from_static(&[
                "id",
                "name",
                "displayName",
                "formattedAddress",
                "shortFormattedAddress",
                "location",
                "rating",
                "userRatingCount",
                "types",
                "primaryType",
                "primaryTypeDisplayName",
                "priceLevel",
                "priceRange",
                "businessStatus",
                "photos",
                "nationalPhoneNumber",
                "internationalPhoneNumber",
                "websiteUri",
                "googleMapsUri",
                "googleMapsLinks",
                "googleMapsTypeLabel",
                "regularOpeningHours",
                "currentOpeningHours",
                "currentSecondaryOpeningHours",
                "regularSecondaryOpeningHours",
                "addressComponents",
                "adrFormatAddress",
                "plusCode",
                "postalAddress",
                "viewport",
                "attributions",
                "iconMaskBaseUri",
                "iconBackgroundColor",
                "openingDate",
                "utcOffsetMinutes",
                "timeZone",
                "pureServiceAreaBusiness",
                "movedPlace",
                "movedPlaceId",
                "consumerAlert",
                "accessibilityOptions",
                "addressDescriptor",
            ])
        })
    }

    /// `Enterprise + Atmosphere` preset for Place Details: every modelled field.
    pub fn details_atmosphere() -> &'static Self {
        static MASK: std::sync::OnceLock<FieldMask> = std::sync::OnceLock::new();
        MASK.get_or_init(Self::place_details_mask)
    }

    fn place_details_mask() -> Self {
        Self::from_static(&[
            "id",
            "name",
            "displayName",
            "formattedAddress",
            "shortFormattedAddress",
            "location",
            "rating",
            "userRatingCount",
            "types",
            "primaryType",
            "priceLevel",
            "businessStatus",
            "photos",
            "nationalPhoneNumber",
            "internationalPhoneNumber",
            "websiteUri",
            "googleMapsUri",
            "regularOpeningHours",
            "currentOpeningHours",
            "currentSecondaryOpeningHours",
            "regularSecondaryOpeningHours",
            "addressComponents",
            "adrFormatAddress",
            "plusCode",
            "postalAddress",
            "primaryTypeDisplayName",
            "viewport",
            "attributions",
            "googleMapsTypeLabel",
            "editorialSummary",
            "iconMaskBaseUri",
            "iconBackgroundColor",
            "openingDate",
            "utcOffsetMinutes",
            "pureServiceAreaBusiness",
            "movedPlace",
            "movedPlaceId",
            "reviews",
            "takeout",
            "delivery",
            "dineIn",
            "curbsidePickup",
            "reservable",
            "servesBreakfast",
            "servesLunch",
            "servesDinner",
            "servesBeer",
            "servesWine",
            "servesBrunch",
            "servesVegetarianFood",
            "outdoorSeating",
            "liveMusic",
            "menuForChildren",
            "servesCocktails",
            "servesDessert",
            "servesCoffee",
            "goodForChildren",
            "allowsDogs",
            "restroom",
            "goodForGroups",
            "goodForWatchingSports",
            "paymentOptions",
            "parkingOptions",
            "accessibilityOptions",
            "timeZone",
            "generativeSummary",
            "reviewSummary",
            "consumerAlert",
            "googleMapsLinks",
            "priceRange",
            "evChargeOptions",
            "addressDescriptor",
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_paths_with_commas() {
        let mask = FieldMask::new(vec![
            "places.id".to_owned(),
            "places.displayName".to_owned(),
        ])
        .unwrap();
        assert_eq!(mask.header_value(), "places.id,places.displayName");
        assert_eq!(mask.paths().len(), 2);
    }

    #[test]
    fn from_paths_builds_from_borrowed_paths() {
        // Audit A50-024: the borrowed constructor applies the
        // same rules and serves the default plus one composition.
        let mask = FieldMask::from_paths(["places.id", "places.name"]).unwrap();
        assert_eq!(mask.header_value(), "places.id,places.name");
        let extended = FieldMask::from_paths(
            FieldMask::text_search_default()
                .paths()
                .iter()
                .map(String::as_str)
                .chain(["places.reviews"]),
        )
        .unwrap();
        assert_eq!(
            extended.header_value(),
            format!(
                "{},places.reviews",
                FieldMask::text_search_default().header_value()
            )
        );
        assert_eq!(
            FieldMask::from_paths(["places.*"]).unwrap_err().kind(),
            "config"
        );
    }

    #[test]
    fn defaults_are_shared_statics() {
        // Audit A50-038: a default is built once and borrowed on
        // every call, never rebuilt from its statics.
        assert!(std::ptr::eq(
            FieldMask::text_search_default(),
            FieldMask::text_search_default()
        ));
        assert!(std::ptr::eq(
            FieldMask::nearby_search_default(),
            FieldMask::nearby_search_default()
        ));
        assert!(std::ptr::eq(
            FieldMask::place_details_default(),
            FieldMask::place_details_default()
        ));
    }

    #[test]
    fn rejects_empty_mask() {
        assert_eq!(FieldMask::new(vec![]).unwrap_err().kind(), "config");
    }

    #[test]
    fn rejects_bad_paths() {
        for bad in ["", " places.id", "places.id ", "places.id,places.name"] {
            let err = FieldMask::new(vec![bad.to_owned()]).unwrap_err();
            assert_eq!(err.kind(), "config", "path {bad:?} should be rejected");
        }
    }

    #[test]
    fn rejects_control_characters() {
        // An interior control character is rejected only by the F13
        // control character clause: it is not whitespace, so the trimmed
        // comparison cannot catch it. (A trailing newline would also be
        // caught by the older trimmed check, so it cannot isolate F13.)
        let err = FieldMask::new(vec!["places.\u{1}id".to_owned()]).unwrap_err();
        assert_eq!(err.kind(), "config");
    }

    #[test]
    fn rejects_interior_whitespace_duplicates_and_bad_segments() {
        // R4-11, one rejected shape per rule: interior whitespace,
        // a duplicated path, an empty segment, a wildcard segment,
        // and a non-ASCII character (which HeaderValue would otherwise
        // pass as obs-text bytes).
        for bad in [
            "places.display Name",
            "places..id",
            ".places.id",
            "places.id.",
            "*",
            "places.*",
            "places.idé",
        ] {
            let err = FieldMask::new(vec![bad.to_owned()]).unwrap_err();
            assert_eq!(err.kind(), "config", "path {bad:?} should be rejected");
        }
        let err = FieldMask::new(vec!["places.id".to_owned(), "places.id".to_owned()]).unwrap_err();
        assert_eq!(err.kind(), "config");
    }

    #[test]
    fn rejects_wildcard_characters_inside_segments() {
        // Audit round 2, A50-008: the wildcard refusal used to
        // cover only a segment that is exactly the wildcard, so
        // segments carrying the character in other shapes passed
        // every check in the constructor. The refusal now covers
        // the character anywhere in a segment, on the same
        // widening ground the rule states. The deliberately
        // looser call time grammar otherwise stands: a snake_case
        // path the construction grammar refuses still builds here.
        for bad in ["**", "a*", "places.*x", "places.display*Name"] {
            let err = FieldMask::new(vec![bad.to_owned()]).unwrap_err();
            assert_eq!(err.kind(), "config", "path {bad:?} should be rejected");
        }
        assert!(FieldMask::new(vec!["places.display_name".to_owned()]).is_ok());
    }

    #[test]
    fn rejects_oversized_masks() {
        // R4-11: the path count and the joined header length are
        // bounded; both constructions fail as config errors.
        let many: Vec<String> = (0..101).map(|i| format!("places.f{i}")).collect();
        assert_eq!(FieldMask::new(many).unwrap_err().kind(), "config");
        let long = vec![format!("places.{}", "x".repeat(5000))];
        assert_eq!(FieldMask::new(long).unwrap_err().kind(), "config");
    }

    #[test]
    fn construction_grammar_accepts_wire_paths() {
        // The valid side of the Python construction check, whose
        // refusals are mirrored in the next test (tests/test_client.py
        // test_field_mask_grammar_rejects_semantic_errors and
        // tests/test_round31.py test_mask_plain_members_behave_as_before).
        for good in [
            "places.displayName",
            "places.id",
            "places.addressComponents",
            "id",
            "name",
            "nextPageToken",
            "ab",
            "aB.cD9",
        ] {
            assert!(valid_path(good.as_bytes()), "path {good:?} should be valid");
        }
    }

    #[test]
    fn construction_grammar_rejects_the_python_refusals() {
        // Mirrors the refusal list of the Python grammar test in
        // tests/test_client.py (snake_case, empty segments, stray
        // punctuation, spaces, wildcards and one letter segments),
        // plus the shapes the core call time grammar test above
        // already names and the non ASCII and surrogate forms the
        // byte crossing can carry.
        for bad in [
            "",
            "a",
            "places.i",
            "a.b",
            "ab.c",
            "places.display_name",
            "places..rating",
            "places.",
            ".places",
            "not a field!!!",
            "a b",
            "not a path",
            "*",
            "places.*",
            " places.id",
            "places.id ",
            "places.id,places.name",
            "places.display Name",
        ] {
            assert!(
                !valid_path(bad.as_bytes()),
                "path {bad:?} should be invalid"
            );
        }
        assert!(!valid_path("places.idé".as_bytes()));
        // A lone surrogate crosses in surrogatepass form as the
        // three bytes ED A0 80, which sit outside the segment
        // alphabet like every other non ASCII byte.
        assert!(!valid_path(b"places.id\xed\xa0\x80"));
    }

    #[test]
    fn construction_grammar_first_byte_rule_and_tail_digits() {
        // The first byte of a segment must be an ASCII letter, a
        // rule the all bytes alphanumeric test behind it cannot
        // state on its own. A digit led segment is long enough
        // and alphanumeric throughout and still refused, in the
        // first segment and in later segments alike, and a
        // segment opening on a multibyte character is refused at
        // the same test. Digits are free in every later position,
        // down to the two byte floor.
        for bad in ["1a", "9abc", "ab.1c", "ab.cd.2e"] {
            assert!(
                !valid_path(bad.as_bytes()),
                "path {bad:?} should be invalid"
            );
        }
        assert!(!valid_path(b"\xc3\xa9b.cd"));
        for good in ["a1", "Z9", "ab.c2"] {
            assert!(valid_path(good.as_bytes()), "path {good:?} should be valid");
        }
    }

    #[test]
    fn construction_grammar_refuses_separator_made_empty_segments() {
        // The split hands the length floor one empty segment for
        // every separator standing at an edge or doubled, and
        // the floor refuses each before the first byte index the
        // census names runs, which is why these shapes answer
        // false rather than panicking. A path of separators
        // alone carries no other content, and doubled separators
        // at the start, the end and the middle each leave their
        // empty segment behind.
        for bad in [".", "..", "...", "..ab", "ab..", "ab...cd", "ab.cd.."] {
            assert!(
                !valid_path(bad.as_bytes()),
                "path {bad:?} should be invalid"
            );
        }
    }

    #[test]
    fn construction_grammar_refuses_bytes_outside_the_segment_alphabet() {
        // The segment alphabet is ASCII letters and digits, and
        // every other byte is refused in a segment. The refusal
        // lists above name the space, the comma, the underscore,
        // the asterisk and the bang and the non ASCII shapes, but
        // the asterisk and the bang stand there in shapes that
        // other rules refuse first, the length floor for the
        // asterisk and the spaces for the bang, so neither byte
        // decides a verdict there. This test names the rest of
        // the boundary and both of those again in a deciding
        // seat, so an edit that admits one more byte to the
        // alphabet fails here instead of passing both suites in
        // silence. The hyphen and the tab open the list, in a
        // tail, at the head of a segment and across segments.
        for bad in [
            "places.display-name",
            "places.-name",
            "ab.cd-ef",
            "places.display\tname",
            "ab.c\td",
            "places.display+name",
            "places.display/name",
        ] {
            assert!(
                !valid_path(bad.as_bytes()),
                "path {bad:?} should be invalid"
            );
        }
        // The printable punctuation, one tail probe each in a
        // segment that is well formed in every other respect, so
        // the probed byte alone decides the verdict. The bang
        // and the asterisk stand here because the shapes that
        // name them above are refused on other grounds. The
        // hyphen, the plus and the slash stand in the literal
        // shapes above, and the comma and the underscore decide
        // in the refusal lists above.
        for byte in [
            b'!', b'"', b'#', b'$', b'%', b'&', b'\'', b'(', b')', b'*', b':', b';', b'<', b'=',
            b'>', b'?', b'@', b'[', b'\\', b']', b'^', b'`', b'{', b'|', b'}', b'~',
        ] {
            let path = [b'a', b'b', byte, b'c', b'd'];
            assert!(
                !valid_path(&path),
                "byte {byte:#04x} should be refused in a segment tail"
            );
        }
        // The control range, the tab inside it, the delete byte
        // and the whole non ASCII range answer the same way.
        for byte in (0x00u8..=0x1f).chain([0x7f]).chain(0x80..=0xff) {
            let path = [b'a', b'b', byte, b'c', b'd'];
            assert!(
                !valid_path(&path),
                "byte {byte:#04x} should be refused in a segment tail"
            );
        }
    }

    #[test]
    fn construction_grammar_accepts_paths_past_the_constructor_caps() {
        // The construction grammar carries no length cap and no
        // segment count cap of its own. The caps live in
        // FieldMask::new, on the joined header value and on the
        // path count of one mask, and the module doc warns the
        // two rule sets are not interchangeable. A single
        // segment far past the header cap and a path holding
        // more segments than the constructor allows in one mask
        // are both well formed here.
        let long_segment = vec![b'a'; 5000];
        assert!(valid_path(&long_segment));
        let many_segments = (0..150).map(|_| "ab").collect::<Vec<_>>().join(".");
        assert!(valid_path(many_segments.as_bytes()));
    }

    #[test]
    fn first_invalid_path_names_the_first_failure() {
        let paths: Vec<Vec<u8>> = ["places.id", "places.rating"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        assert_eq!(first_invalid_path(&paths), None);
        let mixed: Vec<Vec<u8>> = ["places.id", "x", "also bad", "places.rating"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        assert_eq!(first_invalid_path(&mixed), Some(1));
        assert_eq!(first_invalid_path(&[]), None);
    }

    #[test]
    fn unique_indices_keeps_first_seen_order() {
        // Mirrors the dedupe half of the Python test
        // test_field_mask_deduplicates_and_set_input_is_deterministic
        // in tests/test_client.py.
        let paths: Vec<Vec<u8>> = ["places.id", "places.id", "places.rating"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        assert_eq!(unique_indices(&paths), vec![0, 2]);
        let distinct: Vec<Vec<u8>> = ["places.id", "places.rating"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        assert_eq!(unique_indices(&distinct), vec![0, 1]);
        let repeated: Vec<Vec<u8>> = ["ab", "ab", "ab"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        assert_eq!(unique_indices(&repeated), vec![0]);
        assert!(unique_indices(&[]).is_empty());
    }

    #[test]
    fn sorted_order_places_strings_first_in_string_order() {
        // Mirrors the set determinism half of the Python test
        // test_field_mask_deduplicates_and_set_input_is_deterministic
        // and the mixed type set ordering behind
        // test_fieldmask_of_mixed_type_set_is_config_error in
        // tests/test_round24.py, where the non string member sorts
        // after every string and is refused by the constructor.
        let keys: Vec<(u8, Vec<u8>)> = [
            (0u8, b"places.rating".to_vec()),
            (0u8, b"places.id".to_vec()),
            (0u8, b"places.name".to_vec()),
        ]
        .to_vec();
        assert_eq!(sorted_order(&keys), vec![1, 2, 0]);
        let mixed: Vec<(u8, Vec<u8>)> =
            [(1u8, b"7".to_vec()), (0u8, b"places.id".to_vec())].to_vec();
        assert_eq!(sorted_order(&mixed), vec![1, 0]);
        // Equal keys keep their materialised order.
        let equal: Vec<(u8, Vec<u8>)> = [(0u8, b"ab".to_vec()), (0u8, b"ab".to_vec())].to_vec();
        assert_eq!(sorted_order(&equal), vec![0, 1]);
        assert!(sorted_order(&[]).is_empty());
    }

    #[test]
    fn defaults_are_valid_and_distinct() {
        let text = FieldMask::text_search_default();
        let nearby = FieldMask::nearby_search_default();
        let details = FieldMask::place_details_default();
        assert!(text.header_value().contains("nextPageToken"));
        assert!(!nearby.header_value().contains("nextPageToken"));
        assert!(details.header_value().starts_with("id,"));
        // Re-validating a default through the checked constructor succeeds.
        assert!(FieldMask::new(details.paths().to_vec()).is_ok());
    }

    #[test]
    fn defaults_carry_their_full_header_values() {
        // Audit A50-181: the defaults' full contents are pinned as
        // literals, transcribed against the Python tuples in
        // fields.py, so a one-sided edit to a core default list
        // fails here instead of moving a derived expectation with
        // it.
        assert_eq!(
            FieldMask::text_search_default().header_value(),
            "places.id,places.name,nextPageToken"
        );
        assert_eq!(
            FieldMask::nearby_search_default().header_value(),
            "places.id,places.name"
        );
        assert_eq!(FieldMask::place_details_default().header_value(), "id,name");
        assert_eq!(
            FieldMask::search_enterprise().header_value(),
            "places.id,places.name,places.displayName,places.formattedAddress,\
             places.location,places.rating,places.userRatingCount,places.types,\
             places.primaryType,places.priceLevel,places.businessStatus,\
             places.photos,nextPageToken"
        );
        assert_eq!(
            FieldMask::details_atmosphere().header_value(),
            "id,name,displayName,formattedAddress,shortFormattedAddress,\
             location,rating,userRatingCount,types,primaryType,priceLevel,\
             businessStatus,photos,nationalPhoneNumber,\
             internationalPhoneNumber,websiteUri,googleMapsUri,\
             regularOpeningHours,currentOpeningHours,\
             currentSecondaryOpeningHours,regularSecondaryOpeningHours,\
             addressComponents,adrFormatAddress,plusCode,postalAddress,\
             primaryTypeDisplayName,viewport,attributions,\
             googleMapsTypeLabel,editorialSummary,iconMaskBaseUri,\
             iconBackgroundColor,openingDate,utcOffsetMinutes,\
             pureServiceAreaBusiness,movedPlace,movedPlaceId,reviews,\
             takeout,delivery,dineIn,curbsidePickup,reservable,\
             servesBreakfast,servesLunch,servesDinner,servesBeer,servesWine,\
             servesBrunch,servesVegetarianFood,outdoorSeating,liveMusic,\
             menuForChildren,servesCocktails,servesDessert,servesCoffee,\
             goodForChildren,allowsDogs,restroom,goodForGroups,\
             goodForWatchingSports,paymentOptions,parkingOptions,\
             accessibilityOptions,timeZone,generativeSummary,reviewSummary,\
             consumerAlert,googleMapsLinks,priceRange,evChargeOptions,\
             addressDescriptor"
        );
    }

    #[test]
    fn billing_tier_classifies_presets_and_subpaths() {
        assert_eq!(
            FieldMask::place_details_default().billing_tier(Some(EndpointKind::PlaceDetails)),
            BillingTier::IdsOnly
        );
        assert_eq!(
            FieldMask::details_essentials().billing_tier(Some(EndpointKind::PlaceDetails)),
            BillingTier::Essentials
        );
        assert_eq!(
            FieldMask::details_pro().billing_tier(Some(EndpointKind::PlaceDetails)),
            BillingTier::Pro
        );
        assert_eq!(
            FieldMask::details_enterprise().billing_tier(Some(EndpointKind::PlaceDetails)),
            BillingTier::Enterprise
        );
        assert_eq!(
            FieldMask::details_atmosphere().billing_tier(Some(EndpointKind::PlaceDetails)),
            BillingTier::EnterpriseAtmosphere
        );
        assert_eq!(
            FieldMask::text_search_default().billing_tier(Some(EndpointKind::TextSearch)),
            BillingTier::IdsOnly
        );
        assert_eq!(
            FieldMask::nearby_search_default().billing_tier(Some(EndpointKind::NearbySearch)),
            BillingTier::Pro
        );
        assert_eq!(
            FieldMask::search_pro().billing_tier(Some(EndpointKind::TextSearch)),
            BillingTier::Pro
        );
        assert_eq!(
            FieldMask::search_enterprise().billing_tier(Some(EndpointKind::TextSearch)),
            BillingTier::Enterprise
        );
        assert_eq!(
            FieldMask::search_atmosphere().billing_tier(Some(EndpointKind::TextSearch)),
            BillingTier::EnterpriseAtmosphere
        );
        // Sub-paths inherit their root field's tier.
        assert_eq!(
            mask_tier_for_paths(["places.displayName.text"], None),
            BillingTier::Pro
        );
        assert_eq!(
            mask_tier_for_paths(["currentOpeningHours.openNow"], None),
            BillingTier::Enterprise
        );
        assert_eq!(
            mask_tier_for_paths(["places.id", "places.unknownField"], None),
            BillingTier::Unknown
        );
    }
}
