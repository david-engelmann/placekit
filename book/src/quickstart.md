# Quickstart (Sync & Async)

```bash
pip install placekit
```

## Sync `Client`

```python
from placekit import Client, FieldMask, address

with Client("YOUR_API_KEY", language="en", region="us") as client:
    search = client.text_search("specialty coffee Sydney", fields=FieldMask.search_pro())
    first = search.places[0]
    place = client.place_details(first, fields=FieldMask.details_enterprise())
    city = address.resolve_city(place)
    print(place.display_text, city.value, place.national_phone_number, place.website_uri)
```

Omit `api_key` and `placekit` reads `PLACEKIT_API_KEY` from the environment. Pass `allow_in_event_loop=True` if calling sync `Client` intentionally on a thread with an active asyncio loop.

## Async `AsyncClient`

`AsyncClient` mirrors every method, keyword argument, and return model of `Client`:

```python
import asyncio
from placekit import AsyncClient, FieldMask

async def main():
    async with AsyncClient("YOUR_API_KEY", language="en", region="us") as client:
        res = await client.text_search("bakery Tokyo", fields=FieldMask.search_ids_only())
        canonical_ids = await asyncio.gather(
            *(client.current_place_id(p) for p in res.places)
        )
        print(canonical_ids)

asyncio.run(main())
```
