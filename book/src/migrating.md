# Migrating from `python-google-places`

See the detailed guide in [docs/MIGRATING.md](https://github.com/david-engelmann/placekit/blob/main/docs/MIGRATING.md) for side-by-side ports of every canonical example and removed legacy endpoints (`checkin`, `radar_search`, string locations).

Two key bridges ease existing migrations:

1. **Client-wide defaults:** `Client(language="en", region="us")` matches legacy English/region assumptions globally.
2. **Shape adapter:** `place.to_legacy_details()` converts any typed `Place` into the legacy Place Details `result` dictionary shape with zero extra HTTP calls.
