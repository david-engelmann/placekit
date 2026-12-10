# Field masks

The Places API (New) only returns the fields named in the `X-Goog-FieldMask` header, and billing follows the fields requested. placekit treats the mask as a typed feature instead of a string you assemble by hand.

```python
from placekit import FieldMask

result = client.text_search(
    "cafes in Sydney",
    fields=FieldMask("places.displayName", "places.rating"),
)
```

Any iterable of path strings works too, and `FieldMask.of` builds a mask from any such iterable, passing a mask it is handed through unchanged. A mask carries its joined header form on `FieldMask.header_value`, the value sent in the `X-Goog-FieldMask` header, and exposes its highest Google SKU billing tier via `FieldMask.billing_tier` (or `mask_tier(fields, endpoint=...)`). Omit `fields` on a search or details call and that endpoint uses a cost-safe IDs-Only default mask, available as `FieldMask.text_search()`, `FieldMask.nearby_search()`, and `FieldMask.place_details()`. The `normalize_fields` helper in `placekit.fields` turns a fields argument into the plain list of paths it carries, or None when no fields argument was given. Autocomplete takes an optional `fields` mask with no curated default behind it, and `place_photo` takes no `fields` argument at all.

### Billing tier defaults and presets

By default (`fields=None`), `text_search`, `nearby_search`, and `place_details` request only IDs-Only paths (`places.id,places.name,nextPageToken`, `places.id,places.name`, and `id,name`), preventing unexpected Enterprise or Atmosphere SKU billing when `fields` is omitted. Choose an explicit preset method on `FieldMask` when your caller needs richer attributes:

- Search presets: `FieldMask.search_ids_only()`, `FieldMask.search_essentials()`, `FieldMask.search_pro()`, `FieldMask.search_enterprise()`, and `FieldMask.search_atmosphere()`.
- Details presets: `FieldMask.details_ids_only()`, `FieldMask.details_essentials()`, `FieldMask.details_pro()`, `FieldMask.details_enterprise()`, and `FieldMask.details_atmosphere()`.

Compose or adjust any mask cleanly with `FieldMask.with_fields()` and `FieldMask.without_fields()`, or combine two masks with `mask_a | mask_b`. Note that Places Search treats address and location paths under the Pro SKU, while Place Details bills those paths under Essentials; `mask_tier(fields, endpoint=...)` and `FieldMask.billing_tier` classify both accurately.

Two facts about details masks belong beside that invitation. The path root differs by endpoint. Search and nearby masks name their paths under the `places` prefix, as the example above does, while place details mask paths are bare field names with no prefix, so the details form of the example above is `FieldMask("id", "displayName", "rating")`. A details mask must also still name `id` or `name`, the two identity paths. Drop both and the call raises `DecodeError` even on a well-formed response, because a details result carrying no identity is the wrong shape entirely rather than a place with unrequested attributes. Both the curated default (`FieldMask.details_ids_only()`) and every `details_*` preset name both, so the floor only bites a hand-built narrower mask.

### Reading attributes the mask did not request

A place from a search or default call only carries the fields the mask asked for. Reading an attribute outside the mask gives None, an empty list, or an empty default, never an error and never a fabricated value, and the object cannot say whether the field was unrequested or simply had no value. The `raw` attribute on every model is the response body itself rather than a reserialization of the typed fields, so a name sits in `raw` exactly when the response carried that field, and membership in `raw` is an exact record of what arrived. The one exception is `PhotoMedia`, the downloaded photo form, which carries no `raw` because its content bytes are the body. Two habits follow. Check membership in `raw` with the wire name when the distinction matters. Call `place_details` with `fields=FieldMask.details_atmosphere()` (or a narrower `details_enterprise()` / `details_pro()` preset) when the fuller modelled set is needed.

