from dataclasses import dataclass
from typing import Any, Callable, ClassVar, Iterable, Mapping, NoReturn, Optional

__all__ = [
    "AsyncClient",
    "Client",
    "RequestEvent",
    "RetryPolicy",
    "SessionToken",
    "new_session_token",
]

from .exceptions import PlacesError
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

@dataclass(frozen=True, slots=True)
class RequestEvent:
    __match_args__: ClassVar[tuple[str, ...]] = (
        'endpoint',
        'field_mask',
        'status',
        'google_status',
        'latency_ms',
        'request_id',
        'attempt',
        'error',
    )
    endpoint: str
    field_mask: Optional[str]
    status: Optional[int]
    google_status: Optional[str]
    latency_ms: float
    request_id: Optional[str]
    attempt: int
    error: Optional[PlacesError]
    def __init__(
        self,
        endpoint: str,
        field_mask: Optional[str],
        status: Optional[int],
        google_status: Optional[str],
        latency_ms: float,
        request_id: Optional[str],
        attempt: int = ...,
        error: Optional[PlacesError] = ...,
    ) -> None: ...

@dataclass(frozen=True, slots=True)
class RetryPolicy:
    __match_args__: ClassVar[tuple[str, ...]] = (
        'max_retries',
        'initial_backoff',
        'max_backoff',
        'multiplier',
        'jitter',
        'respect_retry_after',
    )
    max_retries: int
    initial_backoff: float
    max_backoff: float
    multiplier: float
    jitter: bool
    respect_retry_after: bool
    def __init__(
        self,
        max_retries: int = ...,
        initial_backoff: float = ...,
        max_backoff: float = ...,
        multiplier: float = ...,
        jitter: bool = ...,
        respect_retry_after: bool = ...,
    ) -> None: ...
    def __post_init__(self) -> None: ...

@dataclass(frozen=True, slots=True)
class SessionToken:
    __match_args__: ClassVar[tuple[str, ...]] = ('value',)
    value: str
    def __init__(self, value: str) -> None: ...
    def __post_init__(self) -> None: ...
    def __str__(self) -> str: ...
    @classmethod
    def generate(cls) -> "SessionToken": ...

def new_session_token() -> SessionToken: ...

class Client:
    def __init__(
        self,
        api_key: Optional[str] = ...,
        *,
        base_url: Optional[str] = ...,
        timeout: Optional[float] = ...,
        max_response_bytes: Optional[int] = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        proxy: Optional[str] = ...,
        retry: Optional[RetryPolicy] = ...,
        on_request: Optional[Callable[[RequestEvent], Any]] = ...,
        allow_in_event_loop: bool = ...,
    ) -> None: ...
    def close(self) -> None: ...
    def __reduce__(self) -> NoReturn: ...
    def __copy__(self) -> NoReturn: ...
    def __deepcopy__(self, memo: dict[Any, Any]) -> NoReturn: ...
    def __enter__(self) -> "Client": ...
    def __exit__(
        self,
        exc_type: object,
        exc_value: object,
        traceback: object,
    ) -> None: ...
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

class AsyncClient:
    def __init__(
        self,
        api_key: Optional[str] = ...,
        *,
        base_url: Optional[str] = ...,
        timeout: Optional[float] = ...,
        max_response_bytes: Optional[int] = ...,
        language: Optional[str] = ...,
        region: Optional[str] = ...,
        proxy: Optional[str] = ...,
        retry: Optional[RetryPolicy] = ...,
        on_request: Optional[Callable[[RequestEvent], Any]] = ...,
    ) -> None: ...
    def close(self) -> None: ...
    def __reduce__(self) -> NoReturn: ...
    def __copy__(self) -> NoReturn: ...
    def __deepcopy__(self, memo: dict[Any, Any]) -> NoReturn: ...
    async def __aenter__(self) -> "AsyncClient": ...
    async def __aexit__(
        self,
        exc_type: object,
        exc_value: object,
        traceback: object,
    ) -> None: ...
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
