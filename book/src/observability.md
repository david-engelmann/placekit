# Telemetry, Retries & Proxies

## Request Hook (`on_request` & `RequestEvent`)

Attach a callback (`Client(..., on_request=fn)` or async coroutine on `AsyncClient`) to record every attempt with endpoint, field mask, HTTP status, Google RPC status, latency in milliseconds, server `request_id`, attempt counter, and translated error. API keys are never exposed.

```python
from placekit import Client, RequestEvent

def log_call(ev: RequestEvent) -> None:
    print(ev.endpoint, ev.field_mask, ev.status, ev.request_id, f"{ev.latency_ms:.1f}ms")

client = Client("YOUR_API_KEY", on_request=log_call)
```

## Opt-In Retries & Per-Call Timeouts

Retries are **off by default**. Pass `RetryPolicy` when you want automatic retries on retryable errors (such as `429 RESOURCE_EXHAUSTED` or transient 5xx), respecting server `Retry-After` delays:

```python
from placekit import Client, RetryPolicy

client = Client(
    "YOUR_API_KEY",
    retry=RetryPolicy(max_retries=3, initial_backoff=0.5, respect_retry_after=True),
    proxy="http://127.0.0.1:8888",
)
place = client.place_details("ChIJ...", timeout=3.0)
```

Proxy settings never read `HTTP_PROXY`/`HTTPS_PROXY` environment variables automatically. Only an explicit `proxy=` URL configures a proxy.

## Session Tokens & Batch Media

- `token = new_session_token()` creates a typed `SessionToken` accepted by both `autocomplete` and `place_details`.
- `client.place_photo_uri(photo, max_width_px=800)` resolves the short-lived CDN URL without downloading bytes.
- `client.place_photos(photos, max_width_px=800, max_concurrency=4)` downloads multiple photos concurrently in Rust (`Client`) or asyncio (`AsyncClient`).
