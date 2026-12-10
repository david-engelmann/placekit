# Global Address Normalization & Legacy Adapters

`placekit.address` runs deterministic, country-aware normalization written in `placekit-core`, operating across both Google Places `addressComponents` and `postalAddress`.

## Country-Aware City Resolution Rules

| Country | Primary Rule | Contested / Fallback Behavior |
| --- | --- | --- |
| `US` / `CA` / `AU` | Prefers `locality` (`primary`) | Documented fallback chain (`postal_town`, `administrative_area_level_2`, `postal_address`) |
| `GB` (UK) | Compares `locality` and `postal_town` | Reports `confidence == "contested"` when they disagree, surfacing the competing candidate explicitly |
| `JP` | Resolves city vs ward/district carriers (`sublocality_level_2`) | Keeps ward and district hierarchy separate |
| `AE` (UAE) | Resolves `locality` when present | Falls back to `postalAddress.locality` (`confidence == "fallback"`) when `addressComponents` omits locality |

```python
from placekit import address

res = address.resolve_city(place)
print(res.value, res.carrier, res.confidence, res.competing_value)
print(address.country_code(place))
print(address.district(place))
print(address.postal_code(place))
```

Test custom Google Places JSON responses across `US`, `GB`, `JP`, `AE`, and `AU` live inside the [WASM Playground](./playground/index.html).

## Legacy Migration Helper (`to_legacy_details`)

If existing code consumes the legacy `python-google-places` Place Details dictionary shape (`geometry.location.{lat,lng}`, `address_components[{long_name,short_name,types}]`, `formatted_phone_number`, `international_phone_number`, `website`, numeric `price_level` 0..4, `opening_hours.weekday_text`), call `place.to_legacy_details()`:

```python
from placekit import Client, FieldMask

with Client("YOUR_API_KEY", language="en", region="us") as client:
    place = client.place_details("ChIJN1t_tDeuEmsRUsoyG83frY4", fields=FieldMask.details_enterprise())
    legacy = place.to_legacy_details()
    print(legacy["geometry"]["location"], legacy["formatted_phone_number"])
```

Zero extra HTTP calls are made; conversion runs purely in memory on already-fetched fields.
