# Migrating from Legacy Clients

See the complete step-by-step guide in [docs/MIGRATING.md](https://github.com/david-engelmann/placekit/blob/main/docs/MIGRATING.md) for side-by-side ports of canonical examples and removed legacy APIs (`checkin`, `radar_search`, raw string locations).

## Quick Concept Mapping

| Legacy (`python-google-places` / v1) | `placekit` (`v1.x`) | Notes |
| --- | --- | --- |
| `GooglePlaces(api_key)` | `Client(api_key, language="en", region="us")` | Set language/region once at client construction |
| `query_result.places[0].get_details()` | `client.place_details(place, fields=FieldMask.details_enterprise())` | Pass explicit `FieldMask` to control SKU billing |
| Raw `place.details` dict | `place.to_legacy_details()` | Drop-in legacy `result` dict adapter in memory |
| `text_search("...", language="en")` | `client.text_search("...", fields=FieldMask.search_pro())` | Omitted `fields` defaults to cost-safe `ids_only` |
| Implicit `HTTP_PROXY` env vars | `Client(..., proxy="http://...")` | Environment proxies are never read implicitly |
| Separate Time Zone API call | `place.time_zone.id` (`FieldMask.details_pro()`) | Time zone id and CLDR version come in Place Details |
