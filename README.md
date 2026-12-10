<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/placekit-lockup-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/placekit-lockup-light.svg" />
  <img alt="placekit - Cost-Safe Google Places API (New) Client" src="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/placekit-lockup-light.svg" width="480" />
</picture>

<p><strong>Cost-safe, strictly typed Google Places API (New) client for Python and Rust.</strong></p>

[![PyPI version](https://img.shields.io/pypi/v/placekit?color=10b981&label=PyPI)](https://pypi.org/project/placekit/)
[![crates.io](https://img.shields.io/crates/v/placekit-core?color=38bdf8&label=crates.io)](https://crates.io/crates/placekit-core)
[![Supported Pythons](https://img.shields.io/pypi/pyversions/placekit)](https://pypi.org/project/placekit/)
[![CI](https://github.com/david-engelmann/placekit/actions/workflows/ci.yml/badge.svg)](https://github.com/david-engelmann/placekit/actions/workflows/ci.yml)
[![Handbook](https://img.shields.io/badge/docs-Handbook%20%26%20WASM%20Playground-38bdf8)](https://david-engelmann.github.io/placekit/)
[![License: MIT](https://img.shields.io/badge/license-MIT-slate)](https://github.com/david-engelmann/placekit/blob/main/LICENSE)

[Interactive WASM Playground](https://david-engelmann.github.io/placekit/playground/) · [Handbook](https://david-engelmann.github.io/placekit/) · [Documentation](https://github.com/david-engelmann/placekit/blob/main/docs/README.md) · [Examples](https://github.com/david-engelmann/placekit/blob/main/examples/README.md) · [Stability Policy](https://github.com/david-engelmann/placekit/blob/main/docs/STABILITY.md) · [Migrating from googleplaces](https://github.com/david-engelmann/placekit/blob/main/docs/MIGRATING.md)

</div>

---

`placekit` wraps the **Google Places API (New)** end to end over one shared Rust core (`placekit-core`, built on `reqwest`, `rustls`, and `Tokio`) with zero Python runtime dependencies and prebuilt `abi3` wheels (`cp310+`).

Google ships the generated `google-maps-places` SDK, which mirrors raw protobuf stubs verbatim. `placekit` is the ergonomic, cost-guarded alternative designed for production backends: omitted `fields` default to **IDs Only**, SKU billing tiers are classified locally before any HTTP call leaves your process, HTTP telemetry exposes `on_request` hooks without leaking API keys, and `placekit.testing` provides first-class offline test doubles and pytest fixtures.

<div align="center">
  <img src="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/demo.gif" alt="placekit quickstart and billing guard demo" width="760" />
</div>

## Contents

- [Why placekit](#why-placekit)
- [Install](#install)
- [Quickstart](#quickstart)
- [Cost-Safe Billing Tiers & Field Masks](#cost-safe-billing-tiers--field-masks)
- [Architecture](#architecture)
- [Observability, Retries & Event Loops](#observability-retries--event-loops)
- [Testing & Stability Promise](#testing--stability-promise)
- [Local Throughput Benchmarks](#local-throughput-benchmarks)
- [Reference & Migration](#reference--migration)
- [License](#license)

## Why `placekit`

| Capability | `placekit` (`v1.x`) | `google-maps-places` (Generated) | `python-google-places` (Legacy) |
| --- | --- | --- | --- |
| Default omitted `fields` cost | **IDs Only** (lowest SKU floor) | Manual / error-prone | Legacy API retired |
| Local Google SKU classifier | `FieldMask.billing_tier` / `mask_tier()` | None | None |
| Sync + Async in one package | `Client` & `AsyncClient` + `allow_in_event_loop` | Separate generated clients | Sync only |
| Runtime Python dependencies | **Zero** (`abi3` Rust core, `rustls` TLS) | Protobuf + gRPC + google-auth stack | `requests` |
| Official offline test doubles | `placekit.testing` + `pytest11` fixtures | Manual mocking | Manual mocking |
| Telemetry hook without key leaks | `on_request` / `RequestEvent` + `request_id` | Raw gRPC interceptors | None |
| Country-aware address normalization | `placekit.address` (`US`/`GB`/`JP`/`AE`/`AU`) | Raw `AddressComponent` list | Raw dict |
| Legacy Places shape bridge | `Place.to_legacy_details()` | None | Native only |

## Install

```bash
pip install placekit
```

Prebuilt `abi3` wheels cover CPython 3.10+ on Linux (`manylinux_2_28` `x86_64` and `aarch64`), macOS (Intel `x86_64` and Apple silicon `arm64`), and Windows (`x64`) with **zero runtime dependencies** and no Rust toolchain required. Every tagged release ships `SHA256SUMS.txt` checksums and SLSA Build Provenance v1 attestations.

Verify an install completely offline:

```bash
python -c "from placekit import FieldMask; mask = FieldMask.details_pro(); print(mask.billing_tier, mask.header_value[:40])"
```

Using Rust directly? Add `placekit-core` from [crates.io](https://crates.io/crates/placekit-core) (or compile with `default-features = false` for `wasm32-unknown-unknown` / offline mask & address evaluation).

## Quickstart

### Sync `Client`

```python
from placekit import Client, FieldMask, address

with Client("YOUR_API_KEY", language="en", region="us") as client:
    # Default search requests IDs Only (places.id, places.name, nextPageToken)
    search = client.text_search("cafes in Sydney")
    first_id = client.current_place_id(search.places[0])  # resolves moved places cheaply

    # Upgrade to explicit Pro or Enterprise SKU presets as needed
    details = client.place_details(first_id, fields=FieldMask.details_enterprise())
    city = address.resolve_city(details)
    print(details.display_text, city.value, details.national_phone_number, details.website_uri)

    # Fetch photo bytes or temporary CDN URLs directly
    uri = client.place_photo_uri(details.photos[0], max_width_px=800)
    print(uri.photo_uri)
```

The API key may be omitted from `Client(...)` or `AsyncClient(...)` to read `PLACEKIT_API_KEY` automatically; construction raises `ConfigError` when neither is present. Pass `skip_http_redirect=True` to `place_photo` instead of downloading bytes directly to receive a `PhotoUriResult` whose `photo_uri` attribute carries the photo URI (`place_photo_uri(...)` wraps this directly), or download multiple photos concurrently with `place_photos(..., max_concurrency=4)`.

### Async `AsyncClient`

`AsyncClient` exposes the exact same method set, keyword parameters, and models on `asyncio`:

```python
import asyncio
from placekit import AsyncClient, FieldMask

async def main():
    async with AsyncClient("YOUR_API_KEY", language="en", region="us") as client:
        res = await client.text_search("cafes in Sydney", fields=FieldMask.search_pro())
        print([p.display_text for p in res.places])

asyncio.run(main())
```

## Cost-Safe Billing Tiers & Field Masks

Google Places API (New) bills every request at the **highest SKU tier** requested in `X-Goog-FieldMask`. `placekit` protects you from silent Atmosphere billing by defaulting omitted `fields` to **IDs Only**, providing 10 curated tier presets, and classifying masks locally in Rust before any network call:

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/billing-tiers-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/billing-tiers-light.svg" />
  <img alt="placekit Google Places SKU billing tier ladder" src="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/billing-tiers-light.svg" width="880" />
</picture>
</div>

| Preset / Helper | Billing Tier (`mask_tier`) | Purpose |
| --- | --- | --- |
| `FieldMask.search_ids_only()` / `FieldMask.details_ids_only()` | `ids_only` | **Default** when `fields` is omitted (`id`, `name`, `nextPageToken`) |
| `FieldMask.details_essentials()` | `essentials` | Place Details address, `location`, `viewport`, `plusCode` |
| `FieldMask.search_pro()` / `FieldMask.details_pro()` | `pro` | `displayName`, `photos`, `timeZone`, `primaryType`, search geometry |
| `FieldMask.search_enterprise()` / `FieldMask.details_enterprise()` | `enterprise` | `rating`, `userRatingCount`, `websiteUri`, `openingHours`, phone numbers |
| `FieldMask.search_atmosphere()` / `FieldMask.details_atmosphere()` | `enterprise_atmosphere` | `reviews`, `editorialSummary`, amenity booleans |

Notice that Search endpoints bill address/location paths under **Pro**, while Place Details bills them under **Essentials**; `mask_tier(fields, endpoint=...)` and `FieldMask.billing_tier` evaluate that distinction accurately. Test masks live in your browser using the [Interactive WASM Playground](https://david-engelmann.github.io/placekit/playground/).

## Architecture

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/how-it-works-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/how-it-works-light.svg" />
  <img alt="placekit Python, PyO3 abi3, and Rust core architecture" src="https://raw.githubusercontent.com/david-engelmann/placekit/main/docs/media/how-it-works-light.svg" width="880" />
</picture>
</div>

- Requests go over **rustls** TLS (no OpenSSL breakage across Linux distros) through one shared Tokio runtime per process (`Client` releases the GIL during Rust I/O).
- Connections never implicitly read `HTTP_PROXY` / `HTTPS_PROXY` environment variables; pass an explicit `proxy="http://..."` when required.
- All decoded models expose their raw JSON response verbatim on `.raw` (except binary `PhotoMedia`).

## Observability, Retries & Event Loops

- **Telemetry (`on_request` & `RequestEvent`):** Inspect every request attempt's `endpoint`, `field_mask`, `status`, `google_status`, `latency_ms`, `request_id`, `attempt`, and `error` (never exposes your API key).
- **Opt-in retries (`RetryPolicy`):** Retries are disabled by default; configure `RetryPolicy(max_retries=3, respect_retry_after=True)` to retry transient `PlacesError` failures while honouring server `Retry-After` delays.
- **Per-call `timeout=`:** Pass `timeout=` on any search, details, autocomplete, or photo call to override client defaults.
- **Typed session tokens:** Mint billing session tokens cleanly with `new_session_token()` / `SessionToken.generate()`, and catch mixed `(cities)` / `(regions)` collections locally before any request.
- **Blocking inside an event loop:** `Client` refuses running loops with `ConfigError` by default; pass `Client(..., allow_in_event_loop=True)` when calling sync methods intentionally on an event-loop thread.
- **Legacy migration bridge:** Call `place.to_legacy_details()` (or `to_legacy_details(place)`) to convert any decoded `Place` into the legacy `result` dict shape during upgrades from `python-google-places`.

## Testing & Stability Promise

`placekit.testing` ships offline test doubles (`FakeClient`, `FakeAsyncClient`), `RecordedCall` inspection, `.add_json_file()` / `.add_response()` loaders, `assert_max_tier()` cost guards, `sample_*_dict()` helpers, and automatic pytest fixtures (`placekit_fake_client` and `placekit_fake_async_client`):

```python
from placekit import FieldMask
from placekit.testing import FakeClient, sample_place_dict

def test_shop_lookup():
    with FakeClient(responses={"place_details": sample_place_dict()}) as fake:
        place = fake.place_details("ChIJN1t_tDeuEmsRUsoyG83frY4", fields=FieldMask.details_pro())
        assert place.display_text == "Google Sydney"
        assert place.time_zone.id == "Australia/Sydney"
        fake.assert_max_tier("pro")
```

All `from_api` decoders on `placekit.models` and public surfaces documented in [docs/STABILITY.md](https://github.com/david-engelmann/placekit/blob/main/docs/STABILITY.md) follow Semantic Versioning starting at `v1.0.0`.

## Local Throughput Benchmarks

Measured locally on Python 3.12.7 (`arm64` Darwin) via [`scripts/bench_local.py`](https://github.com/david-engelmann/placekit/blob/main/scripts/bench_local.py) against offline fixtures and a local HTTP/1.1 loopback stub:

| Benchmark | Measured Throughput | Latency / op |
| --- | --- | --- |
| `FieldMask.details_pro().billing_tier` | **3,773 ops/sec** | `265.06 us` |
| `mask_tier(details_enterprise)` | **1,859 ops/sec** | `537.92 us` |
| `address.resolve_city(richest)` | **5,833 ops/sec** | `171.44 us` |
| `Place.to_legacy_details()` | **10,649 ops/sec** | `93.91 us` |
| `Place.from_api(richest_mall_store)` (deep clone) | **61 ops/sec** | `16.41 ms` |
| `Client.place_details` (loopback HTTP + decode) | **337 ops/sec** | `2.96 ms` |
| `AsyncClient.place_details` (`x100`, sem=16 loopback) | **690 ops/sec** | `1.45 ms avg` |

Reproduce locally: `PYTHONPATH=. python scripts/bench_local.py`.

## Reference & Migration

- [Online Handbook & WASM Playground](https://david-engelmann.github.io/placekit/)
- [Endpoints](https://github.com/david-engelmann/placekit/blob/main/docs/endpoints.md) · [Field Masks](https://github.com/david-engelmann/placekit/blob/main/docs/field-masks.md) · [Constants](https://github.com/david-engelmann/placekit/blob/main/docs/constants.md) · [Addresses](https://github.com/david-engelmann/placekit/blob/main/docs/addresses.md) · [Errors](https://github.com/david-engelmann/placekit/blob/main/docs/errors.md)
- [Normalizing Addresses with placekit](https://github.com/david-engelmann/placekit/blob/main/docs/NORMALIZATION.md) · [Migrating from python-google-places](https://github.com/david-engelmann/placekit/blob/main/docs/MIGRATING.md)
- [API Stability Policy](https://github.com/david-engelmann/placekit/blob/main/docs/STABILITY.md) · [Roadmap](https://github.com/david-engelmann/placekit/blob/main/docs/ROADMAP.md) · [Changelog](https://github.com/david-engelmann/placekit/blob/main/CHANGELOG.md) · [Code of Conduct](https://github.com/david-engelmann/placekit/blob/main/CODE_OF_CONDUCT.md)

## Development & Gate

```bash
python -m venv .venv
.venv/bin/pip install -e '.[dev]'
make check
```

See [docs/README.md](https://github.com/david-engelmann/placekit/blob/main/docs/README.md) and [examples/README.md](https://github.com/david-engelmann/placekit/blob/main/examples/README.md) for contributor details.

## License

MIT: see [LICENSE](https://github.com/david-engelmann/placekit/blob/main/LICENSE).
