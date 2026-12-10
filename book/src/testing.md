# Testing & Recorded Fixtures

`placekit.testing` ships first-class offline test doubles (`FakeClient` and `FakeAsyncClient`) that match `Client` / `AsyncClient` signatures, decode real dictionaries via the `from_api` contract, capture every `RecordedCall`, and enforce billing-tier ceilings in CI.

## Basic Usage & SKU Ceiling Assertions

```python
from placekit import FieldMask
from placekit.testing import FakeClient, sample_place_dict

with FakeClient(responses={"place_details": sample_place_dict()}) as fake:
    place = fake.place_details("ChIJN1t_tDeuEmsRUsoyG83frY4", fields=FieldMask.details_pro())
    assert place.display_text == "Google Sydney"
    assert len(fake.calls) == 1
    assert fake.calls[0].endpoint == "place_details"
    fake.assert_max_tier("pro")
```

Calling `fake.assert_max_tier("pro")` raises `AssertionError` if any recorded search or details call in the test exceeded the allowed SKU ceiling.

## Loading Recorded JSON Fixtures & Queued Responses

Use `.add_response()` or `.add_json_file()` to replay multiple sequential responses or recorded production payloads, and `.set_error()` to verify error-handling paths without touching the network:

```python
from pathlib import Path
from placekit.testing import FakeAsyncClient

async def test_search_then_details(fixture_dir: Path):
    async with FakeAsyncClient() as fake:
        fake.add_json_file("text_search", fixture_dir / "sydney_cafes.json")
        fake.add_json_file("place_details", fixture_dir / "bianco_latte.json")
        res = await fake.text_search("cafe Sydney")
        place = await fake.place_details(res.places[0])
        assert place.id
        fake.assert_max_tier("ids_only")
```

## Pytest Plugin Fixtures (`pytest11`)

Installing `placekit` auto-registers two pytest fixtures with no configuration required:

```python
def test_with_plugin(placekit_fake_client):
    placekit_fake_client.add_response("place_details", {"id": "ChIJ123", "name": "places/ChIJ123"})
    assert placekit_fake_client.current_place_id("ChIJ123") == "ChIJ123"
```

- `placekit_fake_client`: yields a fresh `FakeClient`.
- `placekit_fake_async_client`: yields a fresh `FakeAsyncClient`.

Every model's `.from_api(...)` classmethod is covered by the [API Stability Policy](./stability.md), so recorded JSON fixtures will continue decoding across `1.x` minor releases.
