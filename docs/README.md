# placekit documentation

The README carries the install path and the quickstart, and the published [mdBook Handbook](https://david-engelmann.github.io/placekit/) + [Interactive WASM Playground](https://david-engelmann.github.io/placekit/playground/) provide browsable guides and in-browser field-mask / address testing. This folder holds the detailed reference documents and migration guides:

- [Endpoints](endpoints.md) covers all eight client methods (`text_search`, `nearby_search`, `place_details`, `current_place_id`, `autocomplete`, `place_photo`, `place_photo_uri`, and `place_photos`), keyword arguments, pagination, opening hours, session tokens, and autocomplete predictions.
- [Field masks](field-masks.md) covers `FieldMask` presets and composition, cost-safe IDs-Only defaults, `mask_tier()` billing classification, the identity floor on details masks, and how `.raw` behaves for unrequested attributes.
- [Constants](constants.md) covers the type, language, and ranking vocabularies in `placekit.types`, `placekit.lang`, and `placekit.ranking`, plus early `(cities)` / `(regions)` collection validation.
- [Addresses](addresses.md) covers the `placekit.address` readers, deterministic city resolution across the two carrier sets, and country-specific confidence levels.
- [Errors](errors.md) covers the exception hierarchy, how classification reads the Google envelope before the HTTP status code, and all attributes on API exceptions (`request_id`, `retry_after`, structured violations).
- [Migrating from python-google-places](MIGRATING.md) walks canonical legacy examples across to `placekit` call by call, including `Place.to_legacy_details()`, client-wide `language`/`region` defaults, and removed legacy endpoints.
- [Normalizing addresses with placekit](NORMALIZATION.md) documents address normalization across the recorded fixture corpus (`US`, `GB`, `JP`, `AE`, `AU`), oddities catalogue, and worked recipes.
- [API Stability Policy](STABILITY.md) locks the SemVer 1.0 contract across Python (`placekit`, `placekit.testing`, `from_api`) and Rust (`placekit-core`).
- [Roadmap](ROADMAP.md) tracks shipped `v1.0` capabilities and post-1.0 `1.x` candidates.

The [examples](../examples/) folder holds complete scripts that run offline against recorded responses, with no Google API key needed.
