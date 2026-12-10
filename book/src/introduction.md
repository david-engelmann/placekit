# placekit Handbook

`placekit` is a cost-safe, strictly typed client for the **Google Places API (New)**, built on one Rust core (`placekit-core`, `reqwest`, `rustls`, `Tokio`) with zero-dependency PyO3 `abi3` Python bindings (`cp310+`) and WebAssembly bindings (`placekit-wasm`).

<p align="center">
  <img src="./media/demo.gif" alt="placekit quickstart and billing guard demo" />
</p>

## Why `placekit` Exists

Calling Google Places API (New) safely in production requires solving four problems up front:

1. **Cost surprises:** Requesting or omitting fields carelessly triggers Enterprise or Atmosphere billing across every record. `placekit` defaults omitted `fields=` on search and details calls to **IDs Only** (`id`, `name`, `nextPageToken`), ships 10 curated tier presets (`FieldMask.details_pro()`, `FieldMask.search_enterprise()`), and classifies SKU costs locally (`mask_tier()`, `FieldMask.billing_tier`).
2. **Thread & event-loop safety:** Real-world applications mix blocking web workers and async `asyncio` services. `placekit` ships matching `Client` and `AsyncClient` surfaces over one Tokio runtime, releasing the Python GIL during network I/O and supporting opt-in `allow_in_event_loop=True`.
3. **Observability & testing:** Because HTTP lives in Rust, generic Python HTTP monkeypatches miss wire traffic. `placekit` provides first-class `on_request` telemetry (`RequestEvent`, never carrying keys), `PlacesError.request_id`, and an official `placekit.testing` suite (`FakeClient`, `FakeAsyncClient`, `.assert_max_tier()`, `pytest11` fixtures).
4. **Global addresses & migration:** Parsing `addressComponents` varies across `GB`, `JP`, `AE`, `US`, and `AU`. `placekit.address` encodes deterministic country rules in Rust, and `Place.to_legacy_details()` eases migrations from `python-google-places`.

## Architecture

<p align="center">
  <img src="./media/how-it-works-dark.svg" alt="placekit Python, PyO3 abi3, and Rust core architecture" />
</p>

## Comparison at a Glance

| Capability | `placekit` (`v1.x`) | `google-maps-places` (Generated) | `python-google-places` (Legacy) |
| --- | --- | --- | --- |
| Default omitted `fields` cost | **IDs Only** (lowest SKU floor) | Manual / error-prone | Legacy API retired |
| Local Google SKU classifier | `FieldMask.billing_tier` / `mask_tier()` | None | None |
| Runtime Python dependencies | **Zero** (`abi3` Rust core, `rustls`) | Protobuf + gRPC + google-auth | `requests` |
| Official offline test doubles | `placekit.testing` + `pytest11` fixtures | Manual mocking | Manual mocking |
| Telemetry hook without key leaks | `on_request` / `RequestEvent` | Raw gRPC interceptors | None |

## Install & Try Live

```bash
pip install placekit
```

Or add the Rust crate directly: `cargo add placekit-core`. Want to test field masks and address normalization in your browser first? Launch the **Zero-Server WASM Playground**: [Interactive Playground](./playground/index.html).
