from typing import Any, NoReturn, Optional

__all__ = [
    "ApiError",
    "AuthenticationError",
    "ConfigError",
    "DecodeError",
    "InvalidRequestError",
    "NetworkError",
    "NotFoundError",
    "PlacesError",
    "QuotaError",
    "RateLimitError",
    "raise_translated",
]

class PlacesError(Exception):
    # F-S8, accepted as a known stubtest-silent inaccuracy: kind,
    # status_code and google_status are set at raise time on the
    # instance, and this stub declares them at class level because a
    # stub cannot express raise-time assignment.
    kind: str
    message: str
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
    context: Optional[str]
    def __init__(
        self,
        message: str,
        *,
        status_code: Optional[int] = ...,
        google_status: Optional[str] = ...,
        error_code: Optional[int] = ...,
        details: Optional[list[Any]] = ...,
        field_violations: Optional[list[Any]] = ...,
        quota_violations: Optional[list[Any]] = ...,
        field_violation_entries: Optional[list[Any]] = ...,
        quota_violation_entries: Optional[list[Any]] = ...,
        status_mismatch: bool = ...,
        retryable: bool = ...,
        retry_after: Optional[float] = ...,
        server_message: Optional[str] = ...,
        request_id: Optional[str] = ...,
        context: Optional[str] = ...,
    ) -> None: ...
    def __str__(self) -> str: ...
    def __repr__(self) -> str: ...

class AuthenticationError(PlacesError): ...
class RateLimitError(PlacesError): ...

QuotaError = RateLimitError

class NotFoundError(PlacesError): ...
class InvalidRequestError(PlacesError): ...
class NetworkError(PlacesError): ...
class DecodeError(PlacesError): ...
class ApiError(PlacesError): ...
class ConfigError(PlacesError, ValueError): ...

def raise_translated(
    exc: BaseException, context: Optional[str] = ...
) -> NoReturn: ...
