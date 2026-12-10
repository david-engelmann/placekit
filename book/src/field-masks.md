# Field Masks & Billing Tiers

Google Places API (New) charges every request according to the **highest SKU tier** among the fields named in `X-Goog-FieldMask`.

<p align="center">
  <img src="./media/billing-tiers-dark.svg" alt="placekit Google Places SKU billing tier ladder" />
</p>

## Cost-Safe Defaults

When `fields` is omitted (`fields=None`):

- `text_search`: `places.id,places.name,nextPageToken` (`ids_only`)
- `nearby_search`: `places.id,places.name` (`ids_only`)
- `place_details`: `id,name` (`ids_only`)

## All 10 Named Presets

| Search Preset | Details Preset | Billing Tier | Primary Contents |
| --- | --- | --- | --- |
| `FieldMask.search_ids_only()` | `FieldMask.details_ids_only()` | `ids_only` | `id`, `name`, pagination cursor |
| `FieldMask.search_essentials()` | `FieldMask.details_essentials()` | `essentials` | Details address, `location`, `viewport`, `plusCode` |
| `FieldMask.search_pro()` | `FieldMask.details_pro()` | `pro` | `displayName`, `photos`, `timeZone`, `primaryType`, search geometry |
| `FieldMask.search_enterprise()` | `FieldMask.details_enterprise()` | `enterprise` | `rating`, `userRatingCount`, `websiteUri`, `openingHours`, phones |
| `FieldMask.search_atmosphere()` | `FieldMask.details_atmosphere()` | `enterprise_atmosphere` | `reviews`, `editorialSummary`, amenity booleans |

Notice that Text Search and Nearby Search bill address/location paths under **Pro**, whereas Place Details bills them under **Essentials**. Both `FieldMask.billing_tier` and `mask_tier(fields, endpoint=...)` model that difference locally in Rust.

## Composition & CI Cost Assertions

```python
from placekit import FieldMask, mask_tier

mask = FieldMask.details_pro()
assert mask.billing_tier == "pro"

# Extend or combine presets immutably
custom = FieldMask.details_ids_only().with_fields("displayName", "rating")
assert custom.billing_tier == "enterprise"

narrowed = custom.without_fields("rating")
assert narrowed.billing_tier == "pro"

merged = FieldMask.details_essentials() | FieldMask.details_pro()
assert merged.billing_tier == "pro"

# Search vs. Place Details tier distinction
assert mask_tier(["places.formattedAddress"]) == "pro"
assert mask_tier(["formattedAddress"]) == "essentials"
```

Try every field and preset live in the [WASM Playground](./playground/index.html).
