# API Stability Policy (`v1.0`)

Starting at `v1.0.0`, public symbols across `placekit` (Python) and `placekit-core` (Rust) follow strict Semantic Versioning (`MAJOR.MINOR.PATCH`).

## Versioning Guarantees

- **Zero silent breaking changes:** Breaking changes to covered public APIs happen only in a major `2.0.0+` release, each documented with explicit migration notes in `CHANGELOG.md`.
- **Minor & patch compatibility:** New optional keyword arguments (with backwards-compatible defaults), new model fields, new exception attributes, and new presets arrive only in minor releases.
- **Stable fixtures & decoders:** Every frozen dataclass on `placekit.models` and its `.from_api(...)` classmethod, plus `placekit.testing` (`FakeClient`, `FakeAsyncClient`, `RecordedCall`, `.assert_max_tier()`, pytest fixtures), remain backwards-compatible across `1.x` minor releases.

## Covered Python & Rust Surfaces

- **Clients & Transport (`placekit`):** `Client`, `AsyncClient`, `allow_in_event_loop`, `language`/`region` defaults, `proxy`, `RetryPolicy`, `on_request` / `RequestEvent`, `SessionToken` / `new_session_token`, and all 8 client methods (`text_search`, `nearby_search`, `place_details`, `current_place_id`, `autocomplete`, `place_photo`, `place_photo_uri`, `place_photos`).
- **Masks, Addresses, Legacy, Exceptions & Constants:** `FieldMask`, `mask_tier()`, `placekit.address`, `Place.to_legacy_details()`, `PlacesError` hierarchy + diagnostic fields (`request_id`, `retry_after`, structured violations), and `placekit.types` / `placekit.lang` / `placekit.ranking`.
- **Rust Crate (`placekit-core`):** Public items compiled with default `http` feature or `--no-default-features`, targeting MSRV `1.88`.

## Wheel Matrix, Provenance & Audits

- Prebuilt `abi3` wheels (`cp310-abi3`) ship for Linux (`manylinux_2_28` `x86_64`, `aarch64`), macOS (`x86_64`, `arm64`), and Windows (`win_amd64`) with zero Python runtime dependencies and embedded full-tree SBOMs.
- Every GitHub Release publishes `SHA256SUMS.txt` checksums and SLSA Build Provenance v1 attestations.
- `cargo audit` and `cargo deny check` run continuously with zero ignored advisories.

Full contract: [docs/STABILITY.md](https://github.com/david-engelmann/placekit/blob/main/docs/STABILITY.md).
