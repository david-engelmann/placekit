# placekit Handbook

`placekit` is a cost-safe, strictly typed client for the **Google Places API (New)**, built on one Rust core (`placekit-core`, `reqwest`, `rustls`, `Tokio`) with thin PyO3 `abi3` Python bindings (`cp310+`) and WebAssembly bindings (`placekit-wasm`).

## Why `placekit` Exists

Calling Places API (New) safely in production requires solving four problems up front:

1. **Cost surprises:** Requesting or omitting fields carelessly triggers Enterprise or Atmosphere billing across every record. `placekit` defaults omitted `fields=` on search and details calls to **IDs Only** (`id`, `name`, `nextPageToken`), ships named presets (`FieldMask.details_pro()`, `FieldMask.search_enterprise()`), and exposes local Google SKU classification (`mask_tier()`, `FieldMask.billing_tier`).
2. **Thread & event-loop safety:** Real-world applications mix blocking web workers and async asyncio services. `placekit` ships matching `Client` and `AsyncClient` surfaces over one Tokio runtime, releasing the Python GIL during network I/O and supporting opt-in `allow_in_event_loop=True`.
3. **Observability & testing:** Because HTTP lives in Rust, generic Python HTTP monkeypatches miss wire traffic. `placekit` gives you first-class `on_request` telemetry (`RequestEvent`, never carrying keys), `PlacesError.request_id`, and an official `placekit.testing` suite (`FakeClient`, `FakeAsyncClient`, `.assert_max_tier()`, `pytest11` fixtures).
4. **Global addresses & migration:** Parsing `addressComponents` varies across `GB`, `JP`, `AE`, `US`, and `AU`. `placekit.address` encodes deterministic country rules in Rust, and `Place.to_legacy_details()` eases migrations from `python-google-places`.

## Try It Without Installing

Launch the **Zero-Server WASM Playground** in browser memory: [Interactive Playground](./playground/index.html).
