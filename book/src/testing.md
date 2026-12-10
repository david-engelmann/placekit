# Testing & Recorded Fixtures

`placekit.testing` ships first-class offline test doubles (`FakeClient` and `FakeAsyncClient`) that match `Client` / `AsyncClient` signatures verbatim, decode real dictionaries via the `from_api` contract, record `RecordedCall` histories, and enforce billing-tier limits in CI.

```python
from placekit import FieldMask
from placekit.testing import FakeClient, sample_place_dict

with FakeClient(responses={"place_details": sample_place_dict()}) as fake:
    place = fake.place_details("ChIJN1t_tDeuEmsRUsoyG83frY4", fields=FieldMask.details_pro())
    assert place.display_text == "Google Sydney"
    fake.assert_max_tier("pro")
```

Pytest users also receive auto-discovered `placekit_fake_client` and `placekit_fake_async_client` fixtures via the package's `pytest11` plugin entry point.
