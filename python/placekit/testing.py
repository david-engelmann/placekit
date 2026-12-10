"""Public testing utilities, fake clients, and recorded-JSON fixture helpers.

The ``from_api`` constructors on all models in ``placekit.models`` (including
``Place.from_api``, ``TextSearchResult.from_api``, ``NearbySearchResult.from_api``,
and ``AutocompleteResult.from_api``) are part of placekit's public stability
contract: recorded Google Places API (New) JSON dictionaries passed to ``from_api``
or loaded into :class:`FakeClient` / :class:`FakeAsyncClient` will continue to
decode cleanly across minor releases.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from dataclasses import dataclass
import inspect
import json
from pathlib import Path
from typing import Any, Callable, Optional

from .client import RequestEvent, SessionToken
from .exceptions import ConfigError, PlacesError
from .fields import (
    FieldsLike,
    NEARBY_SEARCH_FIELDS,
    PLACE_DETAILS_FIELDS,
    TEXT_SEARCH_FIELDS,
    mask_tier,
    normalize_fields,
)
from .models import (
    AutocompleteResult,
    LatLng,
    NearbySearchResult,
    Photo,
    PhotoMedia,
    PhotoUriResult,
    Place,
    PlacePrediction,
    TextSearchResult,
)

__all__ = [
    "FakeAsyncClient",
    "FakeClient",
    "RecordedCall",
    "sample_autocomplete_dict",
    "sample_nearby_search_dict",
    "sample_place_dict",
    "sample_text_search_dict",
]

_TIER_ORDER: dict[str, int] = {
    "ids_only": 0,
    "essentials": 1,
    "pro": 2,
    "enterprise": 3,
    "enterprise_atmosphere": 4,
}


@dataclass(frozen=True, slots=True)
class RecordedCall:
    """One recorded call captured by ``FakeClient`` or ``FakeAsyncClient``."""

    method: str
    args: tuple[Any, ...]
    kwargs: dict[str, Any]
    fields: Optional[list[str]]
    field_mask: Optional[str]
    billing_tier: Optional[str]
    language: Optional[str]
    region: Optional[str]
    session_token: Optional[str]
    timeout: Optional[float]


def sample_place_dict(
    *,
    place_id: str = "ChIJN1t_tDeuEmsRUsoyG83frY4",
    display_name: str = "Google Sydney",
    formatted_address: str = "48 Pirrama Rd, Pyrmont NSW 2009, Australia",
    latitude: float = -33.866489,
    longitude: float = 151.1958561,
    time_zone_id: Optional[str] = "Australia/Sydney",
    moved_place_id: Optional[str] = None,
) -> dict[str, Any]:
    """Build a recorded-JSON dictionary compatible with ``Place.from_api``."""
    payload: dict[str, Any] = {
        "name": f"places/{place_id}",
        "id": place_id,
        "displayName": {"text": display_name, "languageCode": "en"},
        "formattedAddress": formatted_address,
        "location": {"latitude": latitude, "longitude": longitude},
        "types": ["point_of_interest", "establishment"],
        "primaryType": "point_of_interest",
        "businessStatus": "OPERATIONAL",
    }
    if time_zone_id is not None:
        payload["timeZone"] = {"id": time_zone_id, "version": "2025a"}
    if moved_place_id is not None:
        payload["movedPlace"] = f"places/{moved_place_id}"
        payload["movedPlaceId"] = moved_place_id
    return payload


def sample_text_search_dict(
    places: Optional[list[dict[str, Any]]] = None,
    *,
    next_page_token: Optional[str] = None,
) -> dict[str, Any]:
    """Build a recorded-JSON dictionary compatible with ``TextSearchResult.from_api``."""
    payload: dict[str, Any] = {
        "places": list(places) if places is not None else [sample_place_dict()]
    }
    if next_page_token is not None:
        payload["nextPageToken"] = next_page_token
    return payload


def sample_nearby_search_dict(
    places: Optional[list[dict[str, Any]]] = None,
) -> dict[str, Any]:
    """Build a recorded-JSON dictionary compatible with ``NearbySearchResult.from_api``."""
    return {
        "places": list(places) if places is not None else [sample_place_dict()]
    }


def sample_autocomplete_dict(
    *,
    place_id: str = "ChIJN1t_tDeuEmsRUsoyG83frY4",
    text: str = "Google Sydney, Pirrama Road, Pyrmont NSW, Australia",
) -> dict[str, Any]:
    """Build a recorded-JSON dictionary compatible with ``AutocompleteResult.from_api``."""
    return {
        "suggestions": [
            {
                "placePrediction": {
                    "place": f"places/{place_id}",
                    "placeId": place_id,
                    "text": {"text": text},
                }
            }
        ]
    }


def _resolve_place_id(value: str | Place | PlacePrediction) -> str:
    if isinstance(value, Place):
        if not value.id:
            raise ConfigError("Place carries no id", context="testing")
        return value.id
    if isinstance(value, PlacePrediction):
        if not value.place_id:
            raise ConfigError("PlacePrediction carries no place_id", context="testing")
        return value.place_id
    if isinstance(value, str):
        return value
    raise ConfigError(
        f"place_id must be str, Place, or PlacePrediction, got {type(value).__name__}",
        context="testing",
    )


def _resolve_photo_name(value: str | Photo) -> str:
    if isinstance(value, Photo):
        return value.name
    if isinstance(value, str):
        return value
    raise ConfigError(
        f"photo_name must be str or Photo, got {type(value).__name__}",
        context="testing",
    )


def _coerce_token(token: Optional[str | SessionToken]) -> Optional[str]:
    if token is None:
        return None
    if isinstance(token, SessionToken):
        return token.value
    return token


class _FakeBase:
    """Shared offline fake client state for ``FakeClient`` and ``FakeAsyncClient``."""

    def __init__(
        self,
        *,
        responses: Optional[Mapping[str, Any]] = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        on_request: Optional[Callable[[RequestEvent], Any]] = None,
    ) -> None:
        self._language = language
        self._region = region
        self._on_request = on_request
        self._closed = False
        self.calls: list[RecordedCall] = []
        self._static: dict[str, Any] = {}
        self._queues: dict[str, list[Any]] = {}
        if responses is not None:
            for key, val in responses.items():
                if isinstance(val, list):
                    self._queues[key] = list(val)
                else:
                    self._static[key] = val

    def close(self) -> None:
        """Close this fake client."""
        self._closed = True

    def add_response(self, method: str, response: Any) -> None:
        """Enqueue a response payload, model, callable, or exception for ``method``."""
        self._queues.setdefault(method, []).append(response)

    def add_json_file(self, method: str, path: str | Path) -> None:
        """Load JSON from ``path`` and enqueue it as the next response for ``method``."""
        raw_text = Path(path).read_text(encoding="utf-8")
        self.add_response(method, json.loads(raw_text))

    def assert_max_tier(self, max_tier: str) -> None:
        """Assert that no recorded call exceeded ``max_tier``."""
        if max_tier not in _TIER_ORDER:
            raise ConfigError(
                f"unknown billing tier {max_tier!r}; expected one of {sorted(_TIER_ORDER)}",
                context="assert_max_tier",
            )
        limit = _TIER_ORDER[max_tier]
        for idx, call in enumerate(self.calls):
            if call.billing_tier is None:
                continue
            rank = _TIER_ORDER.get(call.billing_tier)
            if rank is None or rank > limit:
                raise AssertionError(
                    f"call #{idx} ({call.method}) requested field mask "
                    f"{call.field_mask!r} with billing tier {call.billing_tier!r}, "
                    f"exceeding max_tier={max_tier!r}"
                )

    def _ensure_open(self, method: str) -> None:
        if self._closed:
            raise ConfigError("fake client is closed", context=method)

    def _pop_response(self, method: str) -> Any:
        queue = self._queues.get(method)
        if queue:
            return queue.pop(0)
        if method in self._static:
            return self._static[method]
        if method == "text_search":
            return sample_text_search_dict()
        if method == "nearby_search":
            return sample_nearby_search_dict()
        if method == "place_details":
            return sample_place_dict()
        if method == "autocomplete":
            return sample_autocomplete_dict()
        if method == "place_photo_uri":
            return {"name": "places/ChIJ/photos/fake", "photoUri": "https://example.invalid/photo.jpg"}
        if method == "place_photo":
            return PhotoMedia(
                content=b"\xff\xd8\xff\xe0FAKEJPEG",
                content_type="image/jpeg",
            )
        return None

    def _record(
        self,
        method: str,
        args: tuple[Any, ...],
        kwargs: dict[str, Any],
        *,
        fields: FieldsLike = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        session_token: Optional[str | SessionToken] = None,
        timeout: Optional[float] = None,
    ) -> RecordedCall:
        fields_list = normalize_fields(fields)
        if method == "text_search":
            mask_items = list(fields_list) if fields_list is not None else list(TEXT_SEARCH_FIELDS)
            field_mask: Optional[str] = ",".join(mask_items)
            tier: Optional[str] = mask_tier(mask_items, endpoint=method)
        elif method == "nearby_search":
            mask_items = list(fields_list) if fields_list is not None else list(NEARBY_SEARCH_FIELDS)
            field_mask = ",".join(mask_items)
            tier = mask_tier(mask_items, endpoint=method)
        elif method == "place_details":
            mask_items = list(fields_list) if fields_list is not None else list(PLACE_DETAILS_FIELDS)
            field_mask = ",".join(mask_items)
            tier = mask_tier(mask_items, endpoint=method)
        elif method == "autocomplete":
            field_mask = ",".join(fields_list) if fields_list is not None else None
            tier = None
        else:
            field_mask = None
            tier = None

        call = RecordedCall(
            method=method,
            args=args,
            kwargs=dict(kwargs),
            fields=fields_list,
            field_mask=field_mask,
            billing_tier=tier,
            language=self._language if language is None else language,
            region=self._region if region is None else region,
            session_token=_coerce_token(session_token),
            timeout=timeout,
        )
        self.calls.append(call)
        return call

    def _materialize_sync(
        self,
        method: str,
        call: RecordedCall,
        converter: Callable[[dict[str, Any]], Any],
    ) -> Any:
        raw = self._pop_response(method)
        if callable(raw) and not isinstance(raw, type):
            raw = raw(call)
        if isinstance(raw, Exception):
            if self._on_request is not None:
                status = raw.status_code if isinstance(raw, PlacesError) else None
                gstatus = raw.google_status if isinstance(raw, PlacesError) else None
                req_id = raw.request_id if isinstance(raw, PlacesError) else None
                err_obj = raw if isinstance(raw, PlacesError) else None
                self._on_request(
                    RequestEvent(
                        endpoint=method,
                        field_mask=call.field_mask,
                        status=status,
                        google_status=gstatus,
                        latency_ms=0.1,
                        request_id=req_id,
                        attempt=1,
                        error=err_obj,
                    )
                )
            raise raw
        if self._on_request is not None:
            self._on_request(
                RequestEvent(
                    endpoint=method,
                    field_mask=call.field_mask,
                    status=200,
                    google_status=None,
                    latency_ms=0.1,
                    request_id="fake-req-1",
                    attempt=1,
                    error=None,
                )
            )
        if isinstance(raw, dict):
            return converter(raw)
        if isinstance(raw, (str, Path)):
            return converter(json.loads(Path(raw).read_text(encoding="utf-8")))
        return raw


class FakeClient(_FakeBase):
    """Drop-in offline test double for ``placekit.Client``."""

    def __enter__(self) -> "FakeClient":
        return self

    def __exit__(self, exc_type: object, exc_value: object, traceback: object) -> None:
        self.close()

    def text_search(
        self,
        query: str,
        *,
        fields: FieldsLike = None,
        page_token: Optional[str] = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        rank_preference: Optional[str] = None,
        open_now: Optional[bool] = None,
        price_levels: Optional[Iterable[str]] = None,
        strict_type_filtering: Optional[bool] = None,
        included_type: Optional[str] = None,
        location_bias: Optional[Mapping[str, Any]] = None,
        location_restriction: Optional[Mapping[str, Any]] = None,
        page_size: Optional[int] = None,
        min_rating: Optional[float] = None,
        ev_options: Optional[Mapping[str, Any]] = None,
        search_along_route: Optional[Mapping[str, Any]] = None,
        routing_parameters: Optional[Mapping[str, Any]] = None,
        include_pure_service_area_businesses: Optional[bool] = None,
        include_future_opening_businesses: Optional[bool] = None,
        timeout: Optional[float] = None,
    ) -> TextSearchResult:
        self._ensure_open("text_search")
        call = self._record(
            "text_search",
            (query,),
            {
                "page_token": page_token,
                "rank_preference": rank_preference,
                "open_now": open_now,
                "price_levels": price_levels,
                "strict_type_filtering": strict_type_filtering,
                "included_type": included_type,
                "location_bias": location_bias,
                "location_restriction": location_restriction,
                "page_size": page_size,
                "min_rating": min_rating,
                "ev_options": ev_options,
                "search_along_route": search_along_route,
                "routing_parameters": routing_parameters,
                "include_pure_service_area_businesses": include_pure_service_area_businesses,
                "include_future_opening_businesses": include_future_opening_businesses,
            },
            fields=fields,
            language=language,
            region=region,
            timeout=timeout,
        )
        return self._materialize_sync("text_search", call, TextSearchResult.from_api)

    def nearby_search(
        self,
        location: LatLng | tuple[float, float] | list[float] | Mapping[str, Any],
        radius_m: float,
        *,
        fields: FieldsLike = None,
        included_types: Optional[Iterable[str]] = None,
        excluded_types: Optional[Iterable[str]] = None,
        max_results: Optional[int] = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        rank_preference: Optional[str] = None,
        included_primary_types: Optional[Iterable[str]] = None,
        excluded_primary_types: Optional[Iterable[str]] = None,
        routing_parameters: Optional[Mapping[str, Any]] = None,
        include_future_opening_businesses: Optional[bool] = None,
        timeout: Optional[float] = None,
    ) -> NearbySearchResult:
        self._ensure_open("nearby_search")
        call = self._record(
            "nearby_search",
            (location, radius_m),
            {
                "included_types": included_types,
                "excluded_types": excluded_types,
                "max_results": max_results,
                "rank_preference": rank_preference,
                "included_primary_types": included_primary_types,
                "excluded_primary_types": excluded_primary_types,
                "routing_parameters": routing_parameters,
                "include_future_opening_businesses": include_future_opening_businesses,
            },
            fields=fields,
            language=language,
            region=region,
            timeout=timeout,
        )
        return self._materialize_sync("nearby_search", call, NearbySearchResult.from_api)

    def place_details(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        fields: FieldsLike = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        session_token: Optional[str | SessionToken] = None,
        timeout: Optional[float] = None,
    ) -> Place:
        self._ensure_open("place_details")
        resolved = _resolve_place_id(place_id)
        call = self._record(
            "place_details",
            (resolved,),
            {},
            fields=fields,
            language=language,
            region=region,
            session_token=session_token,
            timeout=timeout,
        )
        return self._materialize_sync("place_details", call, Place.from_api)

    def current_place_id(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        timeout: Optional[float] = None,
    ) -> str:
        place = self.place_details(
            place_id, fields=("id", "movedPlaceId"), timeout=timeout
        )
        return place.moved_place_id or place.id

    def autocomplete(
        self,
        input_text: str,
        *,
        fields: FieldsLike = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        session_token: Optional[str | SessionToken] = None,
        included_region_codes: Optional[Iterable[str]] = None,
        include_query_predictions: Optional[bool] = None,
        location_bias: Optional[Mapping[str, Any]] = None,
        location_restriction: Optional[Mapping[str, Any]] = None,
        origin: Optional[
            LatLng | tuple[float, float] | list[float] | Mapping[str, Any]
        ] = None,
        input_offset: Optional[int] = None,
        included_primary_types: Optional[Iterable[str]] = None,
        include_pure_service_area_businesses: Optional[bool] = None,
        include_future_opening_businesses: Optional[bool] = None,
        timeout: Optional[float] = None,
    ) -> AutocompleteResult:
        self._ensure_open("autocomplete")
        call = self._record(
            "autocomplete",
            (input_text,),
            {
                "included_region_codes": included_region_codes,
                "include_query_predictions": include_query_predictions,
                "location_bias": location_bias,
                "location_restriction": location_restriction,
                "origin": origin,
                "input_offset": input_offset,
                "included_primary_types": included_primary_types,
                "include_pure_service_area_businesses": include_pure_service_area_businesses,
                "include_future_opening_businesses": include_future_opening_businesses,
            },
            fields=fields,
            language=language,
            region=region,
            session_token=session_token,
            timeout=timeout,
        )
        return self._materialize_sync("autocomplete", call, AutocompleteResult.from_api)

    def place_photo(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        skip_http_redirect: bool = False,
        timeout: Optional[float] = None,
    ) -> PhotoMedia | PhotoUriResult:
        self._ensure_open("place_photo")
        name = _resolve_photo_name(photo_name)
        method_key = "place_photo_uri" if skip_http_redirect else "place_photo"
        call = self._record(
            "place_photo",
            (name,),
            {
                "max_width_px": max_width_px,
                "max_height_px": max_height_px,
                "skip_http_redirect": skip_http_redirect,
            },
            timeout=timeout,
        )
        if skip_http_redirect:
            return self._materialize_sync(
                method_key,
                call,
                lambda raw: PhotoUriResult(
                    photo_uri=str(raw["photoUri"]),
                    name=str(raw.get("name", name)),
                    raw=dict(raw),
                ),
            )
        res = self._materialize_sync(
            method_key,
            call,
            lambda raw: PhotoMedia(
                content=bytes(raw.get("content", raw.get("data", b""))),
                content_type=raw.get("content_type", "image/jpeg"),
            ),
        )
        return res

    def place_photo_uri(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        timeout: Optional[float] = None,
    ) -> PhotoUriResult:
        result = self.place_photo(
            photo_name,
            max_width_px=max_width_px,
            max_height_px=max_height_px,
            skip_http_redirect=True,
            timeout=timeout,
        )
        assert isinstance(result, PhotoUriResult)
        return result

    def place_photos(
        self,
        photos: Iterable[str | Photo],
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        max_concurrency: int = 4,
        timeout: Optional[float] = None,
    ) -> list[PhotoMedia]:
        out: list[PhotoMedia] = []
        for photo in photos:
            media = self.place_photo(
                photo,
                max_width_px=max_width_px,
                max_height_px=max_height_px,
                skip_http_redirect=False,
                timeout=timeout,
            )
            assert isinstance(media, PhotoMedia)
            out.append(media)
        return out


class FakeAsyncClient(_FakeBase):
    """Drop-in offline test double for ``placekit.AsyncClient``."""

    async def __aenter__(self) -> "FakeAsyncClient":
        return self

    async def __aexit__(
        self, exc_type: object, exc_value: object, traceback: object
    ) -> None:
        self.close()

    async def _emit_and_materialize(
        self,
        method: str,
        call: RecordedCall,
        converter: Callable[[dict[str, Any]], Any],
    ) -> Any:
        saved_hook = self._on_request
        self._on_request = None
        try:
            try:
                value = self._materialize_sync(method, call, converter)
            except Exception as exc:
                if saved_hook is not None:
                    status = exc.status_code if isinstance(exc, PlacesError) else None
                    gstatus = exc.google_status if isinstance(exc, PlacesError) else None
                    req_id = exc.request_id if isinstance(exc, PlacesError) else None
                    err_obj = exc if isinstance(exc, PlacesError) else None
                    res = saved_hook(
                        RequestEvent(
                            endpoint=method,
                            field_mask=call.field_mask,
                            status=status,
                            google_status=gstatus,
                            latency_ms=0.1,
                            request_id=req_id,
                            attempt=1,
                            error=err_obj,
                        )
                    )
                    if inspect.isawaitable(res):
                        await res
                raise
            if saved_hook is not None:
                res = saved_hook(
                    RequestEvent(
                        endpoint=method,
                        field_mask=call.field_mask,
                        status=200,
                        google_status=None,
                        latency_ms=0.1,
                        request_id="fake-req-1",
                        attempt=1,
                        error=None,
                    )
                )
                if inspect.isawaitable(res):
                    await res
            return value
        finally:
            self._on_request = saved_hook

    async def text_search(
        self,
        query: str,
        *,
        fields: FieldsLike = None,
        page_token: Optional[str] = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        rank_preference: Optional[str] = None,
        open_now: Optional[bool] = None,
        price_levels: Optional[Iterable[str]] = None,
        strict_type_filtering: Optional[bool] = None,
        included_type: Optional[str] = None,
        location_bias: Optional[Mapping[str, Any]] = None,
        location_restriction: Optional[Mapping[str, Any]] = None,
        page_size: Optional[int] = None,
        min_rating: Optional[float] = None,
        ev_options: Optional[Mapping[str, Any]] = None,
        search_along_route: Optional[Mapping[str, Any]] = None,
        routing_parameters: Optional[Mapping[str, Any]] = None,
        include_pure_service_area_businesses: Optional[bool] = None,
        include_future_opening_businesses: Optional[bool] = None,
        timeout: Optional[float] = None,
    ) -> TextSearchResult:
        self._ensure_open("text_search")
        call = self._record(
            "text_search",
            (query,),
            {
                "page_token": page_token,
                "rank_preference": rank_preference,
                "open_now": open_now,
                "price_levels": price_levels,
                "strict_type_filtering": strict_type_filtering,
                "included_type": included_type,
                "location_bias": location_bias,
                "location_restriction": location_restriction,
                "page_size": page_size,
                "min_rating": min_rating,
                "ev_options": ev_options,
                "search_along_route": search_along_route,
                "routing_parameters": routing_parameters,
                "include_pure_service_area_businesses": include_pure_service_area_businesses,
                "include_future_opening_businesses": include_future_opening_businesses,
            },
            fields=fields,
            language=language,
            region=region,
            timeout=timeout,
        )
        return await self._emit_and_materialize(
            "text_search", call, TextSearchResult.from_api
        )

    async def nearby_search(
        self,
        location: LatLng | tuple[float, float] | list[float] | Mapping[str, Any],
        radius_m: float,
        *,
        fields: FieldsLike = None,
        included_types: Optional[Iterable[str]] = None,
        excluded_types: Optional[Iterable[str]] = None,
        max_results: Optional[int] = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        rank_preference: Optional[str] = None,
        included_primary_types: Optional[Iterable[str]] = None,
        excluded_primary_types: Optional[Iterable[str]] = None,
        routing_parameters: Optional[Mapping[str, Any]] = None,
        include_future_opening_businesses: Optional[bool] = None,
        timeout: Optional[float] = None,
    ) -> NearbySearchResult:
        self._ensure_open("nearby_search")
        call = self._record(
            "nearby_search",
            (location, radius_m),
            {
                "included_types": included_types,
                "excluded_types": excluded_types,
                "max_results": max_results,
                "rank_preference": rank_preference,
                "included_primary_types": included_primary_types,
                "excluded_primary_types": excluded_primary_types,
                "routing_parameters": routing_parameters,
                "include_future_opening_businesses": include_future_opening_businesses,
            },
            fields=fields,
            language=language,
            region=region,
            timeout=timeout,
        )
        return await self._emit_and_materialize(
            "nearby_search", call, NearbySearchResult.from_api
        )

    async def place_details(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        fields: FieldsLike = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        session_token: Optional[str | SessionToken] = None,
        timeout: Optional[float] = None,
    ) -> Place:
        self._ensure_open("place_details")
        resolved = _resolve_place_id(place_id)
        call = self._record(
            "place_details",
            (resolved,),
            {},
            fields=fields,
            language=language,
            region=region,
            session_token=session_token,
            timeout=timeout,
        )
        return await self._emit_and_materialize(
            "place_details", call, Place.from_api
        )

    async def current_place_id(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        timeout: Optional[float] = None,
    ) -> str:
        place = await self.place_details(
            place_id, fields=("id", "movedPlaceId"), timeout=timeout
        )
        return place.moved_place_id or place.id

    async def autocomplete(
        self,
        input_text: str,
        *,
        fields: FieldsLike = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        session_token: Optional[str | SessionToken] = None,
        included_region_codes: Optional[Iterable[str]] = None,
        include_query_predictions: Optional[bool] = None,
        location_bias: Optional[Mapping[str, Any]] = None,
        location_restriction: Optional[Mapping[str, Any]] = None,
        origin: Optional[
            LatLng | tuple[float, float] | list[float] | Mapping[str, Any]
        ] = None,
        input_offset: Optional[int] = None,
        included_primary_types: Optional[Iterable[str]] = None,
        include_pure_service_area_businesses: Optional[bool] = None,
        include_future_opening_businesses: Optional[bool] = None,
        timeout: Optional[float] = None,
    ) -> AutocompleteResult:
        self._ensure_open("autocomplete")
        call = self._record(
            "autocomplete",
            (input_text,),
            {
                "included_region_codes": included_region_codes,
                "include_query_predictions": include_query_predictions,
                "location_bias": location_bias,
                "location_restriction": location_restriction,
                "origin": origin,
                "input_offset": input_offset,
                "included_primary_types": included_primary_types,
                "include_pure_service_area_businesses": include_pure_service_area_businesses,
                "include_future_opening_businesses": include_future_opening_businesses,
            },
            fields=fields,
            language=language,
            region=region,
            session_token=session_token,
            timeout=timeout,
        )
        return await self._emit_and_materialize(
            "autocomplete", call, AutocompleteResult.from_api
        )

    async def place_photo(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        skip_http_redirect: bool = False,
        timeout: Optional[float] = None,
    ) -> PhotoMedia | PhotoUriResult:
        self._ensure_open("place_photo")
        name = _resolve_photo_name(photo_name)
        method_key = "place_photo_uri" if skip_http_redirect else "place_photo"
        call = self._record(
            "place_photo",
            (name,),
            {
                "max_width_px": max_width_px,
                "max_height_px": max_height_px,
                "skip_http_redirect": skip_http_redirect,
            },
            timeout=timeout,
        )
        if skip_http_redirect:
            return await self._emit_and_materialize(
                method_key,
                call,
                lambda raw: PhotoUriResult(
                    photo_uri=str(raw["photoUri"]),
                    name=str(raw.get("name", name)),
                    raw=dict(raw),
                ),
            )
        return await self._emit_and_materialize(
            method_key,
            call,
            lambda raw: PhotoMedia(
                content=bytes(raw.get("content", raw.get("data", b""))),
                content_type=raw.get("content_type", "image/jpeg"),
            ),
        )

    async def place_photo_uri(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        timeout: Optional[float] = None,
    ) -> PhotoUriResult:
        result = await self.place_photo(
            photo_name,
            max_width_px=max_width_px,
            max_height_px=max_height_px,
            skip_http_redirect=True,
            timeout=timeout,
        )
        assert isinstance(result, PhotoUriResult)
        return result

    async def place_photos(
        self,
        photos: Iterable[str | Photo],
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        max_concurrency: int = 4,
        timeout: Optional[float] = None,
    ) -> list[PhotoMedia]:
        out: list[PhotoMedia] = []
        for photo in photos:
            media = await self.place_photo(
                photo,
                max_width_px=max_width_px,
                max_height_px=max_height_px,
                skip_http_redirect=False,
                timeout=timeout,
            )
            assert isinstance(media, PhotoMedia)
            out.append(media)
        return out
