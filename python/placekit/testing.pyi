from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, ClassVar, Optional

from .client import RequestEvent, SessionToken
from .fields import FieldsLike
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

@dataclass(frozen=True, slots=True)
class RecordedCall:
    __match_args__: ClassVar[tuple[str, ...]] = (
        'method',
        'args',
        'kwargs',
        'fields',
        'field_mask',
        'billing_tier',
        'language',
        'region',
        'session_token',
        'timeout',
    )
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
    def __init__(
        self,
        method: str,
        args: tuple[Any, ...],
        kwargs: dict[str, Any],
        fields: Optional[list[str]],
        field_mask: Optional[str],
        billing_tier: Optional[str],
        language: Optional[str],
        region: Optional[str],
        session_token: Optional[str],
        timeout: Optional[float],
    ) -> None: ...

def sample_place_dict(
    *,
    place_id: str = ...,
    display_name: str = ...,
    formatted_address: str = ...,
    latitude: float = ...,
    longitude: float = ...,
    time_zone_id: Optional[str] = ...,
    moved_place_id: Optional[str] = ...,
) -> dict[str, Any]: ...

def sample_text_search_dict(
    places: Optional[list[dict[str, Any]]] = ...,
    *,
    next_page_token: Optional[str] = ...,
) -> dict[str, Any]: ...

def sample_nearby_search_dict(
    places: Optional[list[dict[str, Any]]] = ...,
) -> dict[str, Any]: ...

def sample_autocomplete_dict(
    *,
    place_id: str = ...,
    text: str = ...,
) -> dict[str, Any]: ...

class FakeClient:
    calls: list[RecordedCall]
    def __init__(
        self,
        *,
        responses: Optional[Mapping[str, Any]] = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        on_request: Optional[Callable[[RequestEvent], Any]] = ...,
    ) -> None: ...
    def close(self) -> None: ...
    def add_response(self, method: str, response: Any) -> None: ...
    def add_json_file(self, method: str, path: str | Path) -> None: ...
    def assert_max_tier(self, max_tier: str) -> None: ...
    def __enter__(self) -> "FakeClient": ...
    def __exit__(self, exc_type: object, exc_value: object, traceback: object) -> None: ...
    def text_search(
        self,
        query: str,
        *,
        fields: FieldsLike = ...,
        page_token: Optional[str] = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        rank_preference: Optional[str] = ...,
        open_now: Optional[bool] = ...,
        price_levels: Optional[Iterable[str]] = ...,
        strict_type_filtering: Optional[bool] = ...,
        included_type: Optional[str] = ...,
        location_bias: Optional[Mapping[str, Any]] = ...,
        location_restriction: Optional[Mapping[str, Any]] = ...,
        page_size: Optional[int] = ...,
        min_rating: Optional[float] = ...,
        ev_options: Optional[Mapping[str, Any]] = ...,
        search_along_route: Optional[Mapping[str, Any]] = ...,
        routing_parameters: Optional[Mapping[str, Any]] = ...,
        include_pure_service_area_businesses: Optional[bool] = ...,
        include_future_opening_businesses: Optional[bool] = ...,
        timeout: Optional[float] = ...,
    ) -> TextSearchResult: ...
    def nearby_search(
        self,
        location: LatLng | tuple[float, float] | list[float] | Mapping[str, Any],
        radius_m: float,
        *,
        fields: FieldsLike = ...,
        included_types: Optional[Iterable[str]] = ...,
        excluded_types: Optional[Iterable[str]] = ...,
        max_results: Optional[int] = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        rank_preference: Optional[str] = ...,
        included_primary_types: Optional[Iterable[str]] = ...,
        excluded_primary_types: Optional[Iterable[str]] = ...,
        routing_parameters: Optional[Mapping[str, Any]] = ...,
        include_future_opening_businesses: Optional[bool] = ...,
        timeout: Optional[float] = ...,
    ) -> NearbySearchResult: ...
    def place_details(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        fields: FieldsLike = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        session_token: Optional[str | SessionToken] = ...,
        timeout: Optional[float] = ...,
    ) -> Place: ...
    def current_place_id(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        timeout: Optional[float] = ...,
    ) -> str: ...
    def autocomplete(
        self,
        input_text: str,
        *,
        fields: FieldsLike = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        session_token: Optional[str | SessionToken] = ...,
        included_region_codes: Optional[Iterable[str]] = ...,
        include_query_predictions: Optional[bool] = ...,
        location_bias: Optional[Mapping[str, Any]] = ...,
        location_restriction: Optional[Mapping[str, Any]] = ...,
        origin: Optional[
            LatLng | tuple[float, float] | list[float] | Mapping[str, Any]
        ] = ...,
        input_offset: Optional[int] = ...,
        included_primary_types: Optional[Iterable[str]] = ...,
        include_pure_service_area_businesses: Optional[bool] = ...,
        include_future_opening_businesses: Optional[bool] = ...,
        timeout: Optional[float] = ...,
    ) -> AutocompleteResult: ...
    def place_photo(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        skip_http_redirect: bool = ...,
        timeout: Optional[float] = ...,
    ) -> PhotoMedia | PhotoUriResult: ...
    def place_photo_uri(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        timeout: Optional[float] = ...,
    ) -> PhotoUriResult: ...
    def place_photos(
        self,
        photos: Iterable[str | Photo],
        *,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        max_concurrency: int = ...,
        timeout: Optional[float] = ...,
    ) -> list[PhotoMedia]: ...

class FakeAsyncClient:
    calls: list[RecordedCall]
    def __init__(
        self,
        *,
        responses: Optional[Mapping[str, Any]] = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        on_request: Optional[Callable[[RequestEvent], Any]] = ...,
    ) -> None: ...
    def close(self) -> None: ...
    def add_response(self, method: str, response: Any) -> None: ...
    def add_json_file(self, method: str, path: str | Path) -> None: ...
    def assert_max_tier(self, max_tier: str) -> None: ...
    async def __aenter__(self) -> "FakeAsyncClient": ...
    async def __aexit__(self, exc_type: object, exc_value: object, traceback: object) -> None: ...
    async def text_search(
        self,
        query: str,
        *,
        fields: FieldsLike = ...,
        page_token: Optional[str] = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        rank_preference: Optional[str] = ...,
        open_now: Optional[bool] = ...,
        price_levels: Optional[Iterable[str]] = ...,
        strict_type_filtering: Optional[bool] = ...,
        included_type: Optional[str] = ...,
        location_bias: Optional[Mapping[str, Any]] = ...,
        location_restriction: Optional[Mapping[str, Any]] = ...,
        page_size: Optional[int] = ...,
        min_rating: Optional[float] = ...,
        ev_options: Optional[Mapping[str, Any]] = ...,
        search_along_route: Optional[Mapping[str, Any]] = ...,
        routing_parameters: Optional[Mapping[str, Any]] = ...,
        include_pure_service_area_businesses: Optional[bool] = ...,
        include_future_opening_businesses: Optional[bool] = ...,
        timeout: Optional[float] = ...,
    ) -> TextSearchResult: ...
    async def nearby_search(
        self,
        location: LatLng | tuple[float, float] | list[float] | Mapping[str, Any],
        radius_m: float,
        *,
        fields: FieldsLike = ...,
        included_types: Optional[Iterable[str]] = ...,
        excluded_types: Optional[Iterable[str]] = ...,
        max_results: Optional[int] = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        rank_preference: Optional[str] = ...,
        included_primary_types: Optional[Iterable[str]] = ...,
        excluded_primary_types: Optional[Iterable[str]] = ...,
        routing_parameters: Optional[Mapping[str, Any]] = ...,
        include_future_opening_businesses: Optional[bool] = ...,
        timeout: Optional[float] = ...,
    ) -> NearbySearchResult: ...
    async def place_details(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        fields: FieldsLike = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        session_token: Optional[str | SessionToken] = ...,
        timeout: Optional[float] = ...,
    ) -> Place: ...
    async def current_place_id(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        timeout: Optional[float] = ...,
    ) -> str: ...
    async def autocomplete(
        self,
        input_text: str,
        *,
        fields: FieldsLike = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        session_token: Optional[str | SessionToken] = ...,
        included_region_codes: Optional[Iterable[str]] = ...,
        include_query_predictions: Optional[bool] = ...,
        location_bias: Optional[Mapping[str, Any]] = ...,
        location_restriction: Optional[Mapping[str, Any]] = ...,
        origin: Optional[
            LatLng | tuple[float, float] | list[float] | Mapping[str, Any]
        ] = ...,
        input_offset: Optional[int] = ...,
        included_primary_types: Optional[Iterable[str]] = ...,
        include_pure_service_area_businesses: Optional[bool] = ...,
        include_future_opening_businesses: Optional[bool] = ...,
        timeout: Optional[float] = ...,
    ) -> AutocompleteResult: ...
    async def place_photo(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        skip_http_redirect: bool = ...,
        timeout: Optional[float] = ...,
    ) -> PhotoMedia | PhotoUriResult: ...
    async def place_photo_uri(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        timeout: Optional[float] = ...,
    ) -> PhotoUriResult: ...
    async def place_photos(
        self,
        photos: Iterable[str | Photo],
        *,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        max_concurrency: int = ...,
        timeout: Optional[float] = ...,
    ) -> list[PhotoMedia]: ...
