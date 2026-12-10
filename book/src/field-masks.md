# Field Masks & Billing Tiers

Google Places API (New) charges every request according to the highest SKU tier among the fields named in `X-Goog-FieldMask`.

## Cost-Safe Defaults

When `fields` is omitted (`fields=None`):

- `text_search`: `places.id,places.name,nextPageToken` (`ids_only`)
- `nearby_search`: `places.id,places.name` (`ids_only`)
- `place_details`: `id,name` (`ids_only`)

## Named Presets & Local SKU Classifier

```python
from placekit import FieldMask, mask_tier

mask = FieldMask.details_pro()
print(mask.billing_tier)       # "pro"

custom = FieldMask.details_ids_only().with_fields("displayName", "rating")
print(custom.billing_tier)     # "enterprise"

# Note: Search endpoints bill address & location under Pro,
# whereas Place Details bills them under Essentials.
assert mask_tier(["places.formattedAddress"]) == "pro"
assert mask_tier(["formattedAddress"]) == "essentials"
```

Try every field and preset live in the [WASM Playground](./playground/index.html).
