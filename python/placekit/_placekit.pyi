"""Type stubs for the compiled Rust extension module.

End users do not call this module directly; ``placekit.client`` wraps it.
The request body arguments are the camelCase JSON bodies of the Places API,
deserialized into typed Rust structs on the other side.
"""

from typing import Any, Optional, Sequence, final

__version__: str
__all__ = [
    "CallHandle",
    "Client",
    "PlacesError",
    "__version__",
    "address_city_resolutions",
    "address_component_flags",
    "address_district_resolution",
    "address_first_long_text_index",
    "address_matching_indices",
    "address_postal_code_result",
    "mask_first_invalid_path",
    "mask_sorted_order",
    "mask_tier",
    "mask_unique_indices",
    "mask_valid_path",
    "models_payload_depth_within_limit",
]

# One address component crossing the boundary, its long text,
# its short text and its type names, each as bytes
# (audit A50-095).
_Component = tuple[Optional[bytes], Optional[bytes], Sequence[Optional[bytes]]]

def address_matching_indices(
    components: list[_Component],
    type_name: bytes,
) -> list[int]: ...
def address_first_long_text_index(
    components: list[_Component],
    type_name: bytes,
) -> Optional[int]: ...
# The bool reports whether the chain reached the postal carrier
# before the postal locality field was read. When it is true the
# rows are empty, and the caller reads the field and calls again
# with postal_locality_read set and the read value in hand.
def address_city_resolutions(
    components: list[_Component],
    postal_locality_read: bool,
    country_code: Optional[bytes],
    postal_locality: Optional[bytes],
) -> tuple[
    bool,
    list[
        tuple[
            Optional[bytes], Optional[str], str, Optional[bytes], Optional[bytes], Optional[str]
        ]
    ],
]: ...
def address_district_resolution(
    components: list[_Component],
    country_code: Optional[bytes],
) -> tuple[Optional[bytes], Optional[str], str, Optional[bytes]]: ...
def address_postal_code_result(
    country_code: Optional[bytes],
    component_value: Optional[bytes],
    postal_value: Optional[bytes],
) -> tuple[
    Optional[bytes], Optional[str], str, Optional[bytes], Optional[bytes], Optional[str]
]: ...
def address_component_flags(
    components: list[_Component]
) -> tuple[bool, bool, bool, bool, bool, bool, bool]: ...
def mask_valid_path(path: bytes) -> bool: ...
def mask_first_invalid_path(paths: list[bytes]) -> Optional[int]: ...
def mask_unique_indices(paths: list[bytes]) -> list[int]: ...
# The rank in each key is read as an unsigned 8 bit value. A rank
# outside 0 to 255 raises OverflowError instead of sorting. The
# Python layer itself only ever mints the ranks 0 and 1, for a
# string member and for every other member.
def mask_sorted_order(keys: list[tuple[int, bytes]]) -> list[int]: ...
def mask_tier(paths: list[bytes], endpoint: Optional[str] = ...) -> str: ...
# Each trace event is one integer read as an unsigned 64 bit value,
# packing a kind tag in the lowest bit and a depth in the bits above
# it. A value outside 0 to 18446744073709551615 raises OverflowError.
# The Python layer itself only ever mints the kind tags 0 and 1, for a
# mapping visit and for a sequence visit.
def models_payload_depth_within_limit(trace: list[int]) -> bool: ...

@final
class CallHandle:
    """Handle to one in flight async call (Round 30).

    The call runs on the process runtime and completes into Rust
    state only. The Python layer polls ``is_done`` from its event
    loop thread and collects a finished call with ``take_result``,
    which builds the same result tuple the sync methods return or
    raises the call's ``PlacesError``.
    """

    def is_done(self) -> bool: ...
    def take_result(self) -> Any: ...
    def abort(self) -> None: ...

class PlacesError(Exception):
    kind: str
    status_code: Optional[int]
    google_status: Optional[str]
    error_code: Optional[int]
    details: list[Any]
    field_violations: list[Any]
    quota_violations: list[Any]
    field_violation_entries: list[Any]
    quota_violation_entries: list[Any]
    status_mismatch: bool
    retryable: bool
    retry_after: Optional[float]
    server_message: Optional[str]
    request_id: Optional[str]

@final
class Client:
    def __new__(
        cls,
        api_key: str,
        base_url: Optional[str] = ...,
        timeout: Optional[float] = ...,
        max_response_bytes: Optional[int] = ...,
        proxy: Optional[str] = ...,
    ) -> "Client": ...
    def text_search(
        self, body: dict[str, Any], fields: Optional[list[str]] = ...
    ) -> tuple[dict[str, Any], str, int]: ...
    def text_search_async(
        self, body: dict[str, Any], fields: Optional[list[str]] = ...
    ) -> CallHandle: ...
    def nearby_search(
        self, body: dict[str, Any], fields: Optional[list[str]] = ...
    ) -> tuple[dict[str, Any], str, int]: ...
    def nearby_search_async(
        self, body: dict[str, Any], fields: Optional[list[str]] = ...
    ) -> CallHandle: ...
    def place_details(
        self,
        place_id: str,
        fields: Optional[list[str]] = ...,
        language_code: Optional[str] = ...,
        region_code: Optional[str] = ...,
        session_token: Optional[str] = ...,
    ) -> tuple[dict[str, Any], str, int]: ...
    def place_details_async(
        self,
        place_id: str,
        fields: Optional[list[str]] = ...,
        language_code: Optional[str] = ...,
        region_code: Optional[str] = ...,
        session_token: Optional[str] = ...,
    ) -> CallHandle: ...
    def autocomplete(
        self, body: dict[str, Any], fields: Optional[list[str]] = ...
    ) -> tuple[dict[str, Any], str, int]: ...
    def autocomplete_async(
        self, body: dict[str, Any], fields: Optional[list[str]] = ...
    ) -> CallHandle: ...
    def place_photo(
        self,
        photo_name: str,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        skip_http_redirect: bool = ...,
    ) -> tuple[str, Any, Any, int]: ...
    def place_photo_async(
        self,
        photo_name: str,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        skip_http_redirect: bool = ...,
    ) -> CallHandle: ...
    def text_search_with_meta(
        self,
        body: dict[str, Any],
        fields: Optional[list[str]] = ...,
        timeout: Optional[float] = ...,
    ) -> tuple[dict[str, Any], str, int, Optional[str], float]: ...
    def text_search_with_meta_async(
        self,
        body: dict[str, Any],
        fields: Optional[list[str]] = ...,
        timeout: Optional[float] = ...,
    ) -> CallHandle: ...
    def nearby_search_with_meta(
        self,
        body: dict[str, Any],
        fields: Optional[list[str]] = ...,
        timeout: Optional[float] = ...,
    ) -> tuple[dict[str, Any], str, int, Optional[str], float]: ...
    def nearby_search_with_meta_async(
        self,
        body: dict[str, Any],
        fields: Optional[list[str]] = ...,
        timeout: Optional[float] = ...,
    ) -> CallHandle: ...
    def place_details_with_meta(
        self,
        place_id: str,
        fields: Optional[list[str]] = ...,
        language_code: Optional[str] = ...,
        region_code: Optional[str] = ...,
        session_token: Optional[str] = ...,
        timeout: Optional[float] = ...,
    ) -> tuple[dict[str, Any], str, int, Optional[str], float]: ...
    def place_details_with_meta_async(
        self,
        place_id: str,
        fields: Optional[list[str]] = ...,
        language_code: Optional[str] = ...,
        region_code: Optional[str] = ...,
        session_token: Optional[str] = ...,
        timeout: Optional[float] = ...,
    ) -> CallHandle: ...
    def autocomplete_with_meta(
        self,
        body: dict[str, Any],
        fields: Optional[list[str]] = ...,
        timeout: Optional[float] = ...,
    ) -> tuple[dict[str, Any], str, int, Optional[str], float]: ...
    def autocomplete_with_meta_async(
        self,
        body: dict[str, Any],
        fields: Optional[list[str]] = ...,
        timeout: Optional[float] = ...,
    ) -> CallHandle: ...
    def place_photo_with_meta(
        self,
        photo_name: str,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        skip_http_redirect: bool = ...,
        timeout: Optional[float] = ...,
    ) -> tuple[str, Any, Any, int, Optional[str], float]: ...
    def place_photo_with_meta_async(
        self,
        photo_name: str,
        max_width_px: Optional[int] = ...,
        max_height_px: Optional[int] = ...,
        skip_http_redirect: bool = ...,
        timeout: Optional[float] = ...,
    ) -> CallHandle: ...
    def place_photos_batch(
        self,
        items: list[tuple[str, Optional[int], Optional[int]]],
        max_concurrency: int = ...,
        timeout: Optional[float] = ...,
    ) -> list[tuple[str, Any, Any, int, Optional[str], float]]: ...
