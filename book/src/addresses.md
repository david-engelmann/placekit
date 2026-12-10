# Global Address Normalization & Legacy Adapters

`placekit.address` runs deterministic country-aware rules written in `placekit-core`:

- **US / CA / AU:** Prefers `locality`, with documented fallback chain.
- **GB (UK):** Reports `contested` confidence when `locality` and `postal_town` disagree, keeping both competing values visible.
- **JP / AE:** Resolves city vs district carriers accurately and falls back to `postalAddress.locality` in UAE when components omit locality.

```python
from placekit import address

city = address.resolve_city(place)
print(city.value, city.carrier, city.confidence)
print(address.country_code(place))
```

## Legacy Migration Helper

If existing code parses the legacy Google Places Details dict format (`geometry.location.{lat,lng}`, `address_components[{long_name,short_name,types}]`, `formatted_phone_number`, `price_level` 0..4), call `place.to_legacy_details()`.
