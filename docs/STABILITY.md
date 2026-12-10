# API Stability Policy

This document defines the stability contract for `placekit` and `placekit-core` beginning at `v1.0.0`.

## Semantic Versioning

Both `placekit` (Python package on PyPI) and `placekit-core` (Rust crate on crates.io) follow Semantic Versioning (`MAJOR.MINOR.PATCH`):

- Breaking changes to covered public APIs happen only in a new `MAJOR` release (`2.0.0` and later), never silently in a `MINOR` or `PATCH` release, and each breaking change is documented explicitly in `CHANGELOG.md`.
- New optional keyword arguments (with `None` or backwards-compatible defaults), new model fields, new exception attributes, and new presets or helper functions may arrive in `MINOR` releases.
- Bug fixes, security updates, performance improvements, and documentation updates ship in `PATCH` releases.

## Covered Python Surface (`placekit`)

The following modules, classes, functions, and signatures are covered under `v1.0.0` stability:

- Clients: `Client`, `AsyncClient`, lifecycle context managers (`with` / `async with`), `close()`, `allow_in_event_loop`, `language`/`region` defaults, `proxy`, `retry` (`RetryPolicy`), `on_request` (`RequestEvent`), `SessionToken`, `new_session_token`, and the endpoint methods (`text_search`, `nearby_search`, `place_details`, `current_place_id`, `autocomplete`, `place_photo`, `place_photo_uri`, `place_photos`).
- Field masks & billing tiers: `FieldMask` presets (`search_*`, `details_*`, `text_search`, `nearby_search`, `place_details`), `billing_tier`, `with_fields()`, `without_fields()`, `|`, `header_value`, `paths`, `normalize_fields()`, and `mask_tier()`.
- Models & `from_api`: All frozen dataclasses in `placekit.models` and their `from_api` classmethods. Recorded Google Places API (New) JSON dictionaries passed directly to `from_api` or via `placekit.testing` will continue to decode without breaking schema changes in minor releases.
- Address & legacy helpers: `placekit.address` readers/resolvers and `Place.to_legacy_details()` / `placekit.legacy.to_legacy_details()`.
- Exceptions: `PlacesError` hierarchy (`AuthenticationError`, `RateLimitError`/`QuotaError`, `NotFoundError`, `InvalidRequestError`, `ApiError`, `DecodeError`, `NetworkError`, `ConfigError`) and documented attributes (`kind`, `status_code`, `google_status`, `error_code`, `request_id`, `retryable`, `retry_after`, `field_violations`, `quota_violations`, `field_violation_entries`, `quota_violation_entries`, `server_message`, `context`).
- Testing doubles: `placekit.testing` (`FakeClient`, `FakeAsyncClient`, `RecordedCall`, `sample_*_dict`, `.assert_max_tier()`) and the `placekit_fake_client` / `placekit_fake_async_client` pytest fixtures.
- Constants: `placekit.types`, `placekit.lang`, `placekit.ranking`.

The private native extension `placekit._placekit` is internal implementation detail and is explicitly outside the public stability promise.

## Covered Rust Surface (`placekit-core`)

The public items exported from `placekit_core` (when built with default `http` features or `--no-default-features`) follow Rust SemVer rules. Minimum Supported Rust Version (MSRV) is recorded in `Cargo.toml` (`1.88`) and updated only with explicit changelog notes.

## Python Wheel, ABI & Security Support

- Prebuilt `abi3` wheels (`cp310-abi3`) target CPython 3.10+ across `manylinux_2_28` (`x86_64`, `aarch64`), `macosx` (`x86_64`, `arm64`), and `win_amd64` with zero runtime Python dependencies and no Rust toolchain required at install time.
- Every release publishes `SHA256SUMS.txt` checksums and SLSA Build Provenance v1 attestations.
- The scheduled and CI security audits (`cargo audit` and `cargo deny check`) run with zero ignored advisories in `.cargo/audit.toml` and `deny.toml`.
