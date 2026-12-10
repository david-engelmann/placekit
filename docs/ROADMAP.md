# Roadmap

## v1.0.0 (Shipped)

- **Cost-safe IDs-Only defaults:** Omitted `fields` on `text_search`, `nearby_search`, and `place_details` default to IDs-Only masks (`places.id,places.name,nextPageToken`, `places.id,places.name`, `id,name`), paired with explicit presets (`FieldMask.search_*` / `FieldMask.details_*`) and local SKU classification (`mask_tier` / `FieldMask.billing_tier`).
- **Sync + Async parity over Rust/Tokio/rustls:** Shared `abi3` (`cp310+`) wheels with `allow_in_event_loop=True` opt-in for sync calls inside running event loops.
- **Production observability & resilience:** `on_request` / `RequestEvent` telemetry (never exposing keys), `PlacesError.request_id`, opt-in `RetryPolicy` honouring `retry_after`, per-call `timeout=`, explicit `proxy=` routing, client-wide `language` and `region` defaults, and typed `SessionToken` / `new_session_token()`.
- **Media, moved places, time zones & legacy migration:** `current_place_id()`, `moved_place_id`, `TimeZone.version`, `place_photo_uri()`, bounded-concurrency `place_photos()`, and `Place.to_legacy_details()`.
- **Offline testing & WASM playground:** `placekit.testing` (`FakeClient`, `FakeAsyncClient`, `assert_max_tier`, `pytest11` fixtures) with `from_api` stability guarantee, plus a zero-server Rust/WASM Billing Calculator and Address Normalizer in browser memory.

## Post-1.0 Candidates

- Automatic pagination helpers (`iter_text_search`) respecting page budgets.
- Additional Places API (New) endpoints (`Place Autocomplete` structured highlights / EV station real-time availability extensions) as Google stabilizes them, added strictly backwards-compatibly in `1.x` minor releases.
- Extended WASM browser widgets (cost diffing across two field masks directly in CI PR previews).
