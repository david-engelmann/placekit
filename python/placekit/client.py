"""Sync and async clients for the Google Places API (New).

Both clients share one Rust core and one method set. ``Client`` blocks and
is safe to use from ordinary scripts; ``AsyncClient`` awaits and is the one
to use inside an event loop. Methods return the typed models in
``placekit.models`` and raise the exceptions in ``placekit.exceptions``.
"""

from __future__ import annotations

import asyncio
from dataclasses import dataclass
import inspect
import json
import math
import os
import random
import struct
import time
import uuid
import weakref
from collections.abc import Mapping, Sequence
from typing import Any, Callable, Iterable, NoReturn, Optional

from . import _placekit
from ._placekit import PlacesError as _CorePlacesError
from .exceptions import ConfigError, DecodeError, PlacesError, raise_translated
from .fields import (
    FieldsLike,
    NEARBY_SEARCH_FIELDS,
    PLACE_DETAILS_FIELDS,
    TEXT_SEARCH_FIELDS,
    normalize_fields,
)
from ._guarded import (
    MAX_MATERIALIZED_ITEMS,
    _materialize_bounded,
    _safe_repr,
    _safe_type_name,
)
from .types import COLLECTION_CITIES, COLLECTION_REGIONS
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
    _owned_decode,
)

__all__ = [
    "AsyncClient",
    "Client",
    "RequestEvent",
    "RetryPolicy",
    "SessionToken",
    "new_session_token",
]

_DEFAULT_ENDPOINT_MASKS: dict[str, tuple[str, ...]] = {
    "text_search": TEXT_SEARCH_FIELDS,
    "nearby_search": NEARBY_SEARCH_FIELDS,
    "place_details": PLACE_DETAILS_FIELDS,
}


@dataclass(frozen=True, slots=True)
class RequestEvent:
    """Telemetry snapshot reported to ``on_request`` for one request attempt.

    Never carries API keys or credentials.
    """

    endpoint: str
    field_mask: Optional[str]
    status: Optional[int]
    google_status: Optional[str]
    latency_ms: float
    request_id: Optional[str]
    attempt: int = 1
    error: Optional[PlacesError] = None


@dataclass(frozen=True, slots=True)
class RetryPolicy:
    """Opt-in retry configuration for retryable ``PlacesError`` responses."""

    max_retries: int = 3
    initial_backoff: float = 0.5
    max_backoff: float = 10.0
    multiplier: float = 2.0
    jitter: bool = True
    respect_retry_after: bool = True

    def __post_init__(self) -> None:
        if (
            isinstance(self.max_retries, bool)
            or not isinstance(self.max_retries, int)
            or self.max_retries < 0
            or self.max_retries > 20
        ):
            raise ConfigError(
                "max_retries must be an integer between 0 and 20",
                context="RetryPolicy",
            )
        for name, value in (
            ("initial_backoff", self.initial_backoff),
            ("max_backoff", self.max_backoff),
            ("multiplier", self.multiplier),
        ):
            if (
                isinstance(value, bool)
                or not isinstance(value, (int, float))
                or not math.isfinite(value)
            ):
                raise ConfigError(
                    f"{name} must be a finite number",
                    context="RetryPolicy",
                )
        if self.initial_backoff < 0:
            raise ConfigError(
                "initial_backoff must be non-negative",
                context="RetryPolicy",
            )
        if self.max_backoff < self.initial_backoff:
            raise ConfigError(
                "max_backoff must be at least initial_backoff",
                context="RetryPolicy",
            )
        if self.multiplier < 1.0:
            raise ConfigError(
                "multiplier must be at least 1.0",
                context="RetryPolicy",
            )
        if not isinstance(self.jitter, bool):
            raise ConfigError("jitter must be a bool", context="RetryPolicy")
        if not isinstance(self.respect_retry_after, bool):
            raise ConfigError(
                "respect_retry_after must be a bool",
                context="RetryPolicy",
            )


@dataclass(frozen=True, slots=True)
class SessionToken:
    """Typed billing session token shared across autocomplete and place_details."""

    value: str

    def __post_init__(self) -> None:
        _validate_code_string("session_token", self.value)
        if not self.value.strip():
            raise ConfigError(
                "session_token must not be empty",
                context="SessionToken",
            )

    def __str__(self) -> str:
        return self.value

    @classmethod
    def generate(cls) -> "SessionToken":
        """Create a fresh random UUIDv4 session token."""
        return cls(str(uuid.uuid4()))


def new_session_token() -> SessionToken:
    """Create a fresh ``SessionToken`` for one autocomplete session."""
    return SessionToken.generate()


def _effective_field_mask(
    endpoint: str, fields_list: Optional[list[str]]
) -> Optional[str]:
    if fields_list is not None:
        return ",".join(fields_list)
    default_fields = _DEFAULT_ENDPOINT_MASKS.get(endpoint)
    if default_fields is not None:
        return ",".join(default_fields)
    return None


def _coerce_session_token(
    value: Optional[str | SessionToken],
) -> Optional[str]:
    if value is None:
        return None
    if isinstance(value, SessionToken):
        return _validate_code_string("session_token", value.value)
    return _validate_code_string("session_token", value)


def _retry_delay_seconds(
    policy: RetryPolicy, exc: PlacesError, attempt: int
) -> float:
    if policy.respect_retry_after and exc.retry_after is not None:
        return max(0.0, float(exc.retry_after))
    base = min(
        float(policy.initial_backoff) * (float(policy.multiplier) ** (attempt - 1)),
        float(policy.max_backoff),
    )
    if policy.jitter and base > 0:
        return random.uniform(0.5 * base, base)
    return base


def _guarded_repr(value: Any) -> tuple[str, Optional[Exception]]:
    """Render a caller supplied value for a refusal message and
    capture the failure its raw repr raised, if it raised one.

    The rendered form is the shared safe repr from ._guarded,
    the leaf module, which is the plain repr unchanged wherever
    the repr works, so an ordinary value renders byte identically
    to the raw formatting it replaces. Where the repr raises, the
    safe form names the type through the guarded name reading, or
    stands in the fixed unrepresentable form where even the name
    cannot be read as a plain string. The probe read exists only
    to capture the original exception, so the refusal that uses
    the rendered form can chain it instead of letting it escape
    into the argument wrap, whose generic wording names the
    wrong failure (Round 75, on the Round 65 pattern).
    """
    detonation: Optional[Exception] = None
    try:
        repr(value)
    except Exception as exc:
        detonation = exc
    return _safe_repr(value), detonation


def _guarded_name(value: Any) -> tuple[str, Optional[Exception]]:
    """Read a caller supplied value's type name for a refusal
    message and capture the failure the raw read raised, if it
    raised one.

    The rendering decision is the shared guarded name reading
    from ._guarded, the leaf module. Where the name reads as a plain
    string it is returned unchanged, so an ordinary value names
    its type byte identically to the raw read it replaces. Where
    the name cannot be read as a plain string, because the read
    raised or because it answered with something that is not a
    string, the fixed unrepresentable form stands in. The probe
    read exists only to capture the original exception for the
    refusal to chain (Round 75, on the Round 65 pattern).
    """
    detonation: Optional[Exception] = None
    try:
        type(value).__name__
    except Exception as exc:
        detonation = exc
    name = _safe_type_name(value)
    if name is None:
        return "<unrepresentable value>", detonation
    return name, detonation


def _refuse(
    message: str,
    detonation: Optional[Exception],
    *,
    context: Optional[str] = None,
) -> NoReturn:
    """Raise a refusal's ConfigError, chaining the detonation
    its guarded rendering captured, where there was one.

    An ordinary refusal has no detonation and is raised plain,
    exactly as the raw seats raised it. A refusal whose value
    detonated its raw formatting chains that original exception,
    so the caller sees the seat's own explanation and the cause
    that produced it, not the argument wrap's generic wording
    (Round 75).
    """
    error = ConfigError(message, context=context)
    if detonation is not None:
        raise error from detonation
    raise error


def _drop_none(body: dict[str, Any]) -> dict[str, Any]:
    return {key: value for key, value in body.items() if value is not None}


# Argument validators live in two homes in this module, by one
# rule (audit A50-085). The free functions below serve body
# construction and shared parameter materialisation, and the
# staticmethods on _Base serve the call path itself. A new
# validator takes the home of the family it joins.


def _string_list(
    name: str,
    value: Optional[Iterable[str]],
    max_items: Optional[int] = None,
) -> Optional[list[str]]:
    """Materialize an iterable-of-strings parameter exactly once.

    A bare string or bytes value is the classic slip for these slots:
    it is rejected with a ConfigError naming the parameter instead of
    being shredded into one-character items and sent. Every item must
    be a string. An empty result means the parameter is omitted,
    uniformly for every slot. That includes an already exhausted
    generator, which is indistinguishable from an empty one: the
    filter is omitted rather than sent as an empty list, and the
    behavior is the same in every slot (RT5-L2).

    Materialisation is bounded (R20-F01 and F02). ``max_items`` is
    the slot's documented maximum where the API states one; every
    other slot materialises under the universal ceiling
    ``MAX_MATERIALIZED_ITEMS``. An iterable that runs past its bound
    is refused with a ConfigError instead of being consumed until
    memory runs out, and anything the iterable raises while being
    read surfaces as a ConfigError with the original exception
    chained (R20-F10). The read itself is the one shared bounded
    loop in ._guarded, the leaf module.

    Every slot this helper serves carries codes (type filters,
    price levels, region codes), so each item passes the same
    character validation the scalar code strings get: an item
    carrying control characters or unpaired surrogates is refused
    with a ConfigError instead of reaching the wire inside the
    request body.
    """
    if value is None:
        return None
    if isinstance(value, (str, bytes)):
        rendered, detonation = _guarded_repr(value)
        _refuse(
            f"{name} must be an iterable of strings, not a single "
            f"string: {rendered}",
            detonation,
        )
    limit = MAX_MATERIALIZED_ITEMS if max_items is None else max_items
    items = _materialize_bounded(
        name, value, limit, documented_maximum=max_items is not None
    )
    for item in items:
        if not isinstance(item, str):
            rendered, detonation = _guarded_repr(item)
            _refuse(
                f"{name} items must be strings, got {rendered}",
                detonation,
            )
        _validate_code_string(name, item)
    return items or None


def _validate_code_string(
    name: str, value: Optional[str]
) -> Optional[str]:
    """Validate a short code string bound for the wire.

    Language and region codes and their kin (the session token, the
    resolved place id, the photo name) must be strings, and they
    must not carry control characters or unpaired surrogates. Both
    are refused here, at the Python layer, with a ConfigError, so a
    value that cannot be a code in any reading no longer reaches
    the wire percent encoded inside a query or a JSON body, and a
    string that cannot be encoded as UTF-8 no longer escapes the
    native conversion as a bare UnicodeEncodeError (R20-F07, F08
    and F09).
    """
    if value is None:
        return None
    if not isinstance(value, str):
        rendered, detonation = _guarded_repr(value)
        _refuse(f"{name} must be a string, got {rendered}", detonation)
    for char in value:
        code = ord(char)
        if code < 0x20 or 0x7F <= code <= 0x9F or 0xD800 <= code <= 0xDFFF:
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must not contain control characters or "
                f"unpaired surrogates, got {rendered}",
                detonation,
            )
    return value


def _validate_bool(name: str, value: Optional[bool]) -> Optional[bool]:
    """Accept only a real bool for a boolean body field.

    Anything else (the string "false", 0/1, a list) used to be coerced
    by truthiness in the conversion layer, silently inverting intent
    on the wire.
    """
    if value is None or isinstance(value, bool):
        return value
    rendered, detonation = _guarded_repr(value)
    _refuse(f"{name} must be a bool, got {rendered}", detonation)


def _validate_coordinate(name: str, value: Any, low: float, high: float) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        rendered, detonation = _guarded_repr(value)
        _refuse(f"{name} must be an int or float, got {rendered}", detonation)
    try:
        result = float(value)
    except OverflowError:
        # A huge int passes the type gate and cannot convert;
        # the finite check below refuses it with this seat's
        # message instead of the builtin escaping (audit
        # A50-133).
        result = math.inf
    except Exception as exc:
        # A caller conversion that raises, a float subclass
        # whose __float__ detonates, refuses with this seat's
        # message and the detonation chained, matching the
        # models layer's whole family catch for the same
        # operation (audit A50-197).
        rendered, detonation = _guarded_repr(value)
        _refuse(
            f"{name} must be finite and within {low:g} to {high:g}, "
            f"got {rendered}",
            detonation if detonation is not None else exc,
        )
    if not math.isfinite(result) or not low <= result <= high:
        rendered, detonation = _guarded_repr(value)
        _refuse(
            f"{name} must be finite and within {low:g} to {high:g}, "
            f"got {rendered}",
            detonation,
        )
    return result


def _validate_lat_lng(
    value: LatLng | tuple[float, float] | list[float] | Mapping[str, Any],
    name: str,
) -> dict[str, float]:
    """Validate one coordinate pair and return it in wire shape.

    Only ordered containers are accepted (LatLng, tuple, list, or a
    wire-shape mapping); a set would unpack latitude and longitude in an
    arbitrary order. Values must be int or float instances,
    bools are not numbers here, NaN and infinity are rejected
    instead of serializing as JSON null, and the ranges match
    the core's.
    """
    if isinstance(value, LatLng):
        latitude: Any = value.latitude
        longitude: Any = value.longitude
    elif isinstance(value, Mapping):
        if "latitude" not in value or "longitude" not in value:
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must carry latitude and longitude, "
                f"got {rendered}",
                detonation,
            )
        latitude = value["latitude"]
        longitude = value["longitude"]
    elif isinstance(value, (tuple, list)):
        if len(value) != 2:
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must be a (latitude, longitude) pair, "
                f"got {rendered}",
                detonation,
            )
        latitude, longitude = value
    else:
        rendered, detonation = _guarded_repr(value)
        _refuse(
            f"{name} must be a LatLng, a (latitude, longitude) pair or "
            f"a latitude/longitude mapping, got {rendered}",
            detonation,
        )
    return {
        "latitude": _validate_coordinate(f"{name} latitude", latitude, -90, 90),
        "longitude": _validate_coordinate(
            f"{name} longitude", longitude, -180, 180
        ),
    }


def _circle_body(
    location: LatLng | tuple[float, float] | list[float] | Mapping[str, Any],
    radius_m: float,
) -> dict[str, Any]:
    if isinstance(radius_m, bool) or not isinstance(radius_m, (int, float)):
        rendered, detonation = _guarded_repr(radius_m)
        _refuse(
            f"radius_m must be a finite int or float, got {rendered}",
            detonation,
        )
    try:
        radius = float(radius_m)
    except OverflowError:
        # A huge int cannot convert; the finite check below
        # refuses it with this seat's message instead of the
        # builtin escaping (audit A50-133).
        radius = math.inf
    except Exception as exc:
        # A caller conversion that raises, a float subclass
        # whose __float__ detonates, refuses with this seat's
        # message and the detonation chained, matching the
        # models layer's whole family catch for the same
        # operation (audit A50-197).
        rendered, detonation = _guarded_repr(radius_m)
        _refuse(
            f"radius_m must be a finite int or float, got {rendered}",
            detonation if detonation is not None else exc,
        )
    if not math.isfinite(radius):
        rendered, detonation = _guarded_repr(radius_m)
        _refuse(
            f"radius_m must be a finite int or float, got {rendered}",
            detonation,
        )
    return {
        "circle": {
            "center": _validate_lat_lng(location, "location"),
            "radius": radius,
        }
    }


#: Wire names of the documented list-of-strings fields that can
#: appear inside the free-form dict body parameters. A bare string in
#: one of these slots is a list the caller forgot to write out; the
#: generic converter iterates a string as a sequence, so it would
#: reach the wire shredded into one-character strings (RT5-L1).
_DICT_LIST_FIELDS = frozenset(
    {
        "connectorTypes",
        "includedTypes",
        "excludedTypes",
        "includedPrimaryTypes",
        "excludedPrimaryTypes",
        "includedRegionCodes",
        "priceLevels",
    }
)

#: The deepest nesting accepted inside a free-form dict body
#: parameter. Past it the structure is cyclic or absurd, and the
#: caller gets a ConfigError instead of a RecursionError.
_MAX_DICT_DEPTH = 128


def _mapping_copy(name: str, value: Mapping) -> dict[str, Any]:
    """Copy one caller mapping under the materialisation ceiling.

    The copy is built from the mapping's item stream through the
    one shared bounded read loop in ._guarded, the leaf module,
    which counts items as they are consumed rather than entries
    stored. A mapping whose stream never ends is refused after
    the ceiling instead of being consumed forever, including a
    stream that cycles over keys it already yielded and so never
    grows the result, and anything the mapping raises while being
    read surfaces as a ConfigError with the original exception
    chained (R20-F01 and F11).

    The items call itself runs inside the stream the bounded
    read consumes, not ahead of it. A generator expression over
    the items call evaluates that call when the expression is
    created, outside the bounded read, so a mapping whose items
    method itself raised escaped ahead of every formatting seat
    and reached the caller unconverted. Inside the stream the
    raise lands on the bounded read like any other, and every
    formatting seat here names the caught exception through the
    safe repr, so an exception whose own repr raises cannot
    break the refusal either (Round 65).
    """

    def item_stream():
        yield from value.items()

    entries = _materialize_bounded(
        name,
        item_stream(),
        MAX_MATERIALIZED_ITEMS,
    )
    try:
        return dict(entries)
    except Exception as exc:
        raise ConfigError(
            f"{name} raised while being read: {_safe_repr(exc)}"
        ) from exc


def _validate_dict_body(
    name: str, value: Any, depth: int = 0, budget: Optional[list] = None
) -> None:
    """Recursively guard one free-form dict body parameter.

    Only the documented list-typed fields are checked, but they are
    checked at any nesting depth, so a bare string can never be
    iterated anywhere in body building. Everything else in these
    dicts is free-form by design and passes through untouched.

    The walk carries a node budget under the universal ceiling, so
    a structure whose nested mappings or sequences never end is
    refused instead of being walked forever (R20-F01). Every
    container the converter can materialise counts toward the
    budget by the same rule, sets and frozensets and every
    sequence, because the converter accepts the sequence protocol
    at the list-typed fields rather than a list of concrete types;
    an uncounted container would carry its members past the
    ceiling whole (Round 81). A string or bytes value is a single
    value and stays a leaf, counted by the entry that carries it.
    """
    if budget is None:
        budget = [MAX_MATERIALIZED_ITEMS]
    if depth > _MAX_DICT_DEPTH:
        raise ConfigError(
            f"{name} is nested deeper than {_MAX_DICT_DEPTH} levels; "
            "check for a self-referential structure"
        )
    if isinstance(value, (str, bytes)):
        return
    if isinstance(value, Mapping):
        for key, item in value.items():
            budget[0] -= 1
            if budget[0] < 0:
                raise ConfigError(
                    f"{name} carries more than "
                    f"{MAX_MATERIALIZED_ITEMS} values; refusing to "
                    "walk an unbounded structure"
                )
            if key in _DICT_LIST_FIELDS and isinstance(item, (str, bytes)):
                key_rendered, detonation = _guarded_repr(key)
                item_rendered, item_detonation = _guarded_repr(item)
                _refuse(
                    f"{name} field {key_rendered} must be a list of "
                    f"strings, not a single string: {item_rendered}",
                    detonation if detonation is not None else item_detonation,
                )
            _validate_dict_body(name, item, depth + 1, budget)
    elif isinstance(value, (set, frozenset, Sequence)):
        for item in value:
            budget[0] -= 1
            if budget[0] < 0:
                raise ConfigError(
                    f"{name} carries more than "
                    f"{MAX_MATERIALIZED_ITEMS} values; refusing to "
                    "walk an unbounded structure"
                )
            _validate_dict_body(name, item, depth + 1, budget)


def _location_body(
    value: Optional[Mapping[str, Any]],
    name: str = "location bias or restriction",
) -> Optional[dict[str, Any]]:
    """Normalize a location bias or restriction mapping into wire shape.

    Callers may describe a circle as ``{"circle": {"center":
    (latitude, longitude), "radius": meters}}`` with the center as a
    ``LatLng``, a tuple, a list or a wire-shape mapping, or pass a
    rectangle with ``low`` and ``high`` corners in any of those forms.
    Values already in wire shape pass through. Coordinates are range
    checked here; the Rust core validates the rest (one shape only,
    bias circle radius within range, bias and restriction mutually
    exclusive). Non-mapping input is a ConfigError, never coerced
    through ``dict(...)``.
    """
    if value is None:
        return None
    if not isinstance(value, Mapping):
        rendered, detonation = _guarded_repr(value)
        _refuse(
            f"location bias or restriction must be a mapping, "
            f"got {rendered}",
            detonation,
        )
    result = _mapping_copy(name, value)
    circle = result.get("circle")
    if isinstance(circle, Mapping):
        circle = _mapping_copy(name, circle)
        if "center" in circle:
            center = circle["center"]
            if isinstance(center, (LatLng, tuple, list, Mapping)):
                circle["center"] = _validate_lat_lng(center, "circle center")
            result["circle"] = circle
    rectangle = result.get("rectangle")
    if isinstance(rectangle, Mapping):
        rectangle = _mapping_copy(name, rectangle)
        for corner in ("low", "high"):
            point = rectangle.get(corner)
            if isinstance(point, (LatLng, tuple, list, Mapping)):
                rectangle[corner] = _validate_lat_lng(
                    point, f"rectangle {corner} corner"
                )
        result["rectangle"] = rectangle
    _validate_dict_body(name, result)
    return result


def _routing_body(value: Optional[Mapping[str, Any]]) -> Optional[dict[str, Any]]:
    """Normalize routing parameters, converting an origin given as a
    ``LatLng``, a tuple, a list or a wire-shape mapping into wire shape."""
    if value is None:
        return None
    if not isinstance(value, Mapping):
        rendered, detonation = _guarded_repr(value)
        _refuse(
            f"routing_parameters must be a mapping, got {rendered}", detonation
        )
    result = _mapping_copy("routing_parameters", value)
    origin = result.get("origin")
    if isinstance(origin, (LatLng, tuple, list, Mapping)):
        result["origin"] = _validate_lat_lng(origin, "routing origin")
    _validate_dict_body("routing_parameters", result)
    return result


def _mapping_body(name: str, value: Optional[Mapping[str, Any]]) -> Optional[dict[str, Any]]:
    """Validate a bare dict escape-hatch parameter's shape."""
    if value is None:
        return None
    if not isinstance(value, Mapping):
        rendered, detonation = _guarded_repr(value)
        _refuse(f"{name} must be a mapping, got {rendered}", detonation)
    result = _mapping_copy(name, value)
    _validate_dict_body(name, result)
    return result


def _photo_result(tagged: tuple[str, Any, Any, int]) -> PhotoMedia | PhotoUriResult:
    """Turn the core's tagged photo tuple into a public model.

    The uri arm carries the typed dict and the response body text.
    The model decodes its attributes from the dict and its ``raw``
    from the parsed body, the same split the JSON endpoints use.
    The status rides as the fourth element of both arms and is
    consumed by the client's conversion wrapper, not here.
    """
    tag, first, second, _status = tagged
    if tag == "uri":
        raw = json.loads(second)
        with _owned_decode(raw):
            return PhotoUriResult.from_api(first, raw=raw)
    if tag == "bytes":
        return PhotoMedia(content=first, content_type=second)
    raise DecodeError(f"photo result carried an unknown tag: {tag!r}")


#: The longest per-request timeout the Python clients accept, in
#: seconds. Beyond an hour a per-request timeout stops meaning
#: anything; the value is rejected as a configuration error instead
#: of being silently treated as no timeout at all.
_MAX_TIMEOUT_SECONDS = 3600

#: The largest response cap the Python clients accept, in bytes;
#: the largest value the native size type holds, which is pointer
#: width on every platform the package builds for. The core
#: refuses a cap of zero at build; this ceiling only keeps an
#: unrepresentable value from reaching the native extraction
#: (audit A50-128).
_MAX_RESPONSE_BYTES_CEILING = 2 ** (8 * struct.calcsize("P")) - 1


class _Base:
    def __init__(
        self,
        api_key: Optional[str] = None,
        *,
        base_url: Optional[str] = None,
        timeout: Optional[float] = None,
        max_response_bytes: Optional[int] = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        proxy: Optional[str] = None,
        retry: Optional[RetryPolicy] = None,
        on_request: Optional[Callable[[RequestEvent], Any]] = None,
    ) -> None:
        # A key left unpassed falls back to the environment, so a
        # caller can keep the key out of source code entirely. The
        # explicit argument always wins, and a value the variable
        # supplies goes through the same guarded validation below
        # as one passed in code. Neither present is a configuration
        # error naming both routes (audit A50-018).
        if api_key is None:
            api_key = os.environ.get("PLACEKIT_API_KEY")
            if api_key is None:
                raise ConfigError(
                    "api_key is required, pass it to the client or set "
                    "the PLACEKIT_API_KEY environment variable",
                    context="client construction",
                )
        # Every read of a caller value in this block is guarded.
        # The key is stripped, scanned and case read, and the
        # timeout is converted, compared and rendered into its
        # own refusal message, and a hostile subclass whose
        # dunder raises on any of those reads used to escape
        # construction as a bare builtin where the methods wrap
        # the same class of failure into ConfigError. The values
        # the messages render go through the safe repr, so the
        # refusal text itself cannot be the escaping read
        # (Round 31, Caller Minor 2 and red team Minor 2).
        try:
            if not isinstance(api_key, str):
                raise ConfigError(
                    f"api_key must be a string, got {_safe_repr(api_key)}"
                )
            if not api_key.strip():
                raise ConfigError("api_key must not be empty")
            if api_key != api_key.strip() or not api_key.isascii() or any(
                char.isspace() for char in api_key
            ):
                raise ConfigError(
                    "api_key must not contain whitespace or non-ASCII characters"
                )
            if base_url is not None and not isinstance(base_url, str):
                raise ConfigError(
                    f"base_url must be a string, got {_safe_repr(base_url)}"
                )
            if timeout is not None and (
                isinstance(timeout, bool)
                or not isinstance(timeout, (int, float))
                or not math.isfinite(timeout)
                or not 0 < timeout <= _MAX_TIMEOUT_SECONDS
            ):
                raise ConfigError(
                    "timeout must be a positive, finite int or float, "
                    f"at most {_MAX_TIMEOUT_SECONDS} seconds, "
                    f"got {_safe_repr(timeout)}"
                )
            if timeout is not None and not isinstance(timeout, float):
                # Coerce the timeout to a plain float here, inside
                # the guard. The native build below extracts its
                # arguments after this block, and extracting an
                # int spends that value's float conversion one
                # more time, outside the guard, so a two faced int
                # subclass whose conversion behaves on the read
                # validation spends and misbehaves on the
                # extraction read crossed construction bare
                # (Round 31 landing repair, red team Minor 1).
                # Passing a plain float onward leaves no caller
                # conversion for the extraction to run. A float
                # instance needs no coercion, because no reader on
                # either side runs a conversion on a float value.
                # The key and the base URL need none either, since
                # their extraction reads the string buffer and
                # fires no dunder at all.
                timeout = float(timeout)
            if max_response_bytes is not None and (
                isinstance(max_response_bytes, bool)
                or not isinstance(max_response_bytes, int)
                or not 1 <= max_response_bytes <= _MAX_RESPONSE_BYTES_CEILING
            ):
                raise ConfigError(
                    "max_response_bytes must be a positive int, "
                    f"got {_safe_repr(max_response_bytes)}"
                )
            if max_response_bytes is not None:
                # Coerce to a plain int inside the guard, for the
                # same reason the timeout is coerced above; the
                # native extraction below must not run a caller
                # conversion outside the guard (audit A50-128).
                max_response_bytes = int(max_response_bytes)
                # The coerced value is judged again, because the
                # range check above read the caller's object and a
                # two faced int can answer its comparisons honestly
                # and coerce to a value outside the range, which
                # the native extraction would refuse with a bare
                # OverflowError outside the ConfigError contract.
                # A plain int cannot misreport itself, so this
                # second check is exact.
                if not 1 <= max_response_bytes <= _MAX_RESPONSE_BYTES_CEILING:
                    raise ConfigError(
                        "max_response_bytes must be a positive int, "
                        f"got {_safe_repr(max_response_bytes)}"
                    )
            language = _validate_code_string("language", language)
            region = _validate_code_string("region", region)
            proxy = _validate_code_string("proxy", proxy)
            if retry is not None and not isinstance(retry, RetryPolicy):
                raise ConfigError(
                    f"retry must be a RetryPolicy or None, got {_safe_repr(retry)}"
                )
            if on_request is not None and not callable(on_request):
                raise ConfigError(
                    f"on_request must be callable or None, got {_safe_repr(on_request)}"
                )
        except ConfigError as exc:
            # The plain refusals above carry no context of their own;
            # annotate the seat in place, the same posture the method
            # wraps take, so every construction failure names the
            # seat alike (audit A50-170).
            if exc.context is None:
                exc.context = "client construction"
            raise
        except Exception as exc:
            raise self._invalid_arguments(
                "client construction", exc
            ) from exc
        self._closed = False
        self._default_language = language
        self._default_region = region
        self._retry = retry
        self._on_request = on_request
        try:
            self._inner = _placekit.Client(
                api_key, base_url, timeout, max_response_bytes, proxy
            )
        except _CorePlacesError as exc:
            raise_translated(exc, "client construction")
        except ValueError as exc:
            # The bindings surface core configuration failures (for
            # example a key that cannot be sent as a header value) as
            # plain ValueError; inside this package they are
            # ConfigError, the one documented type for local misuse.
            raise ConfigError(
                str(exc), context="client construction"
            ) from exc

    # -- lifecycle and duplication -------------------------------------

    def close(self) -> None:
        """Close this client to later calls.

        Idempotent. Closing gates later calls, which raise
        ConfigError, and it does nothing else. It neither cancels
        nor waits for calls already in flight, and those calls
        finish with their own results. It releases nothing natively.
        The native side has no close operation to call, so the
        wrapper simply drops its handle once the gate is set, and a
        call that captured the handle before the gate landed keeps
        it alive until that call completes. Both clients are
        context managers (``with`` for Client, ``async with`` for
        AsyncClient) that close on exit.
        """
        self._closed = True
        self._inner = None

    def _ensure_open(self, context: str):
        """Return the native handle for one call, or refuse.

        The handle is captured here, at call entry, and the caller
        uses the captured handle for the whole call. A close that
        lands while the call is still building its body therefore
        cannot withdraw the handle mid call. The call completes on
        the handle it started with, and only calls that start after
        the close are refused.
        """
        if self._closed:
            raise ConfigError("client is closed", context=context)
        inner = self._inner
        if inner is None:
            raise ConfigError("client is closed", context=context)
        return inner

    def __reduce__(self):
        # The native handle is a live resource; the default pickle
        # error used to name the hidden native class, a phantom
        # "builtins.Client" users never imported.
        raise TypeError(
            "placekit clients hold a live native resource and cannot "
            "be pickled or copied; create a new client instead"
        )

    def __copy__(self):
        return self.__reduce__()

    def __deepcopy__(self, memo):
        return self.__reduce__()

    @staticmethod
    def _with_context(exc: ConfigError, context: str) -> ConfigError:
        """Attach the calling method as context to a locally raised
        ConfigError that does not carry one yet (RC-03).

        The exception is annotated in place and returned, never
        rebuilt and never re-raised as its own cause (Round 24).
        Rebuilding dropped any cause the original already carried,
        and chaining the result to the original rendered one
        failure as a duplicate pair of the same type carrying the
        same message."""
        if exc.context is None:
            exc.context = context
        return exc

    @staticmethod
    def _invalid_arguments(context: str, exc: Exception) -> ConfigError:
        """Wrap a failure a caller supplied object raised while its
        arguments were being validated or materialised.

        Hostile or merely broken caller objects (an int subclass
        whose comparison raises, a string subclass whose formatting
        raises, a mapping whose item access raises) used to escape
        the argument phase as bare builtin exceptions. Local misuse
        has one documented type, so the failure surfaces as a
        ConfigError with the original exception chained (R20-F11,
        F16 and F17).

        The caught exception is named through the safe repr. This
        wrap is the containment layer for the whole argument
        phase, and an exception whose own repr raises reached it
        unformatted from the validators that format nothing, so
        the wrap itself detonated on the very shape it exists to
        contain (Round 65).
        """
        return ConfigError(
            f"an argument for {context} raised while it was being "
            f"validated: {_safe_repr(exc)}",
            context=context,
        )

    def _check_no_running_loop(self, context: str) -> None:
        """A sync call inside a running event loop would freeze the
        whole loop for the request duration unless opted in via
        ``allow_in_event_loop=True``; otherwise refuse and point at
        AsyncClient instead (RC-13)."""
        if getattr(self, "_allow_in_event_loop", False):
            return
        try:
            asyncio.get_running_loop()
        except RuntimeError:
            return
        raise ConfigError(
            "the sync Client cannot be called from a running event "
            "loop; use AsyncClient inside async code",
            context=context,
        )

    @staticmethod
    def _validate_positive_timeout(
        timeout: Optional[float], context: str
    ) -> Optional[float]:
        if timeout is None:
            return None
        try:
            converted = _Base._validate_float_range(
                "timeout",
                timeout,
                0.0,
                float(_MAX_TIMEOUT_SECONDS),
            )
        except ConfigError as exc:
            raise _Base._with_context(exc, context)
        if converted is not None and converted <= 0.0:
            raise ConfigError(
                "timeout must be greater than 0, "
                f"got {_safe_repr(timeout)}",
                context=context,
            )
        return converted

    def _emit_sync_hook(self, event: RequestEvent) -> None:
        if self._on_request is not None:
            self._on_request(event)

    async def _emit_async_hook(self, event: RequestEvent) -> None:
        if self._on_request is not None:
            res = self._on_request(event)
            if inspect.isawaitable(res):
                await res

    def _run_sync_call(
        self,
        endpoint: str,
        field_mask: Optional[str],
        context: str,
        call: Callable[[], Any],
    ) -> Any:
        retry = self._retry
        max_attempts = 1 + retry.max_retries if retry is not None else 1
        attempt = 0
        while True:
            attempt += 1
            t0 = time.monotonic()
            try:
                result = call()
            except _CorePlacesError as exc:
                latency_ms = (time.monotonic() - t0) * 1000.0
                try:
                    raise_translated(exc, context)
                except PlacesError as translated:
                    self._emit_sync_hook(
                        RequestEvent(
                            endpoint=endpoint,
                            field_mask=field_mask,
                            status=translated.status_code,
                            google_status=translated.google_status,
                            latency_ms=latency_ms,
                            request_id=translated.request_id,
                            attempt=attempt,
                            error=translated,
                        )
                    )
                    if retry is not None and attempt < max_attempts and translated.retryable:
                        delay = _retry_delay_seconds(retry, translated, attempt)
                        if delay > 0:
                            time.sleep(delay)
                        continue
                    raise
            if isinstance(result, tuple) and len(result) == 5:
                typed, body_text, status, request_id, latency_ms = result
                self._emit_sync_hook(
                    RequestEvent(
                        endpoint=endpoint,
                        field_mask=field_mask,
                        status=status,
                        google_status=None,
                        latency_ms=latency_ms,
                        request_id=request_id,
                        attempt=attempt,
                        error=None,
                    )
                )
                return (typed, body_text, status)
            if isinstance(result, tuple) and len(result) == 6:
                tag, first, second, status, request_id, latency_ms = result
                self._emit_sync_hook(
                    RequestEvent(
                        endpoint=endpoint,
                        field_mask=field_mask,
                        status=status,
                        google_status=None,
                        latency_ms=latency_ms,
                        request_id=request_id,
                        attempt=attempt,
                        error=None,
                    )
                )
                return (tag, first, second, status)
            return result

    async def _run_async_call(
        self,
        endpoint: str,
        field_mask: Optional[str],
        context: str,
        start_call: Callable[[], Any],
    ) -> Any:
        retry = self._retry
        max_attempts = 1 + retry.max_retries if retry is not None else 1
        attempt = 0
        while True:
            attempt += 1
            t0 = time.monotonic()
            try:
                result = await _await_native(start_call())
            except _CorePlacesError as exc:
                latency_ms = (time.monotonic() - t0) * 1000.0
                try:
                    raise_translated(exc, context)
                except PlacesError as translated:
                    await self._emit_async_hook(
                        RequestEvent(
                            endpoint=endpoint,
                            field_mask=field_mask,
                            status=translated.status_code,
                            google_status=translated.google_status,
                            latency_ms=latency_ms,
                            request_id=translated.request_id,
                            attempt=attempt,
                            error=translated,
                        )
                    )
                    if retry is not None and attempt < max_attempts and translated.retryable:
                        delay = _retry_delay_seconds(retry, translated, attempt)
                        if delay > 0:
                            await asyncio.sleep(delay)
                        continue
                    raise
            if isinstance(result, tuple) and len(result) == 5:
                typed, body_text, status, request_id, latency_ms = result
                await self._emit_async_hook(
                    RequestEvent(
                        endpoint=endpoint,
                        field_mask=field_mask,
                        status=status,
                        google_status=None,
                        latency_ms=latency_ms,
                        request_id=request_id,
                        attempt=attempt,
                        error=None,
                    )
                )
                return (typed, body_text, status)
            if isinstance(result, tuple) and len(result) == 6:
                tag, first, second, status, request_id, latency_ms = result
                await self._emit_async_hook(
                    RequestEvent(
                        endpoint=endpoint,
                        field_mask=field_mask,
                        status=status,
                        google_status=None,
                        latency_ms=latency_ms,
                        request_id=request_id,
                        attempt=attempt,
                        error=None,
                    )
                )
                return (tag, first, second, status)
            return result

    @staticmethod
    def _require_str(name: str, value: Any, context: str) -> str:
        if not isinstance(value, str):
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must be a string, got {rendered}",
                detonation,
                context=context,
            )
        if any(0xD800 <= ord(char) <= 0xDFFF for char in value):
            # An unpaired surrogate can never be encoded as UTF-8,
            # so it can never reach the wire. Left alone it failed
            # inside the native conversion with a message naming
            # the codec instead of the argument the caller must fix
            # (Round 25, the free text half of the scalar slot
            # finding). The refusal names the argument here, where
            # every free text argument is checked.
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must not contain unpaired surrogates, "
                f"got {rendered}",
                detonation,
                context=context,
            )
        return value

    @staticmethod
    def _resolve_place_id(value: Any) -> str:
        """Accept a place id as a string, a Place or a PlacePrediction.

        The object forms read the identifier the object already
        carries. A Place reads its id and a prediction reads its
        place_id, never the prediction place attribute, which is a
        resource name and not an id the details endpoint accepts.
        An object carrying no id raises ConfigError here, because
        that state means the mask that produced the object did
        not request one, and the caller deserves that explanation
        instead of a failure from further down the stack. A
        wrongly typed identifier on a hand built object raises
        ConfigError here too, because the frozen models do not
        type check their fields at construction.
        """
        if isinstance(value, Place):
            resolved = value.id
        elif isinstance(value, PlacePrediction):
            resolved = value.place_id
        elif isinstance(value, str):
            resolved = value
        else:
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"place_id must be a string, a Place or a "
                f"PlacePrediction, got {rendered}",
                detonation,
            )
        if not isinstance(resolved, str):
            name_rendered, detonation = _guarded_name(value)
            resolved_rendered, resolved_detonation = _guarded_repr(
                resolved
            )
            _refuse(
                f"place_id from a {name_rendered} must be "
                f"a string, got {resolved_rendered}",
                detonation if detonation is not None else resolved_detonation,
            )
        if not resolved.strip():
            raise ConfigError(
                "place_id must not be empty. An object form with no "
                "id was produced by a field mask that did not "
                "request one"
            )
        return resolved

    @staticmethod
    def _resolve_photo_args(
        value: Any,
        max_width_px: Optional[int],
        max_height_px: Optional[int],
    ) -> tuple[str, Optional[int], Optional[int]]:
        """Accept a photo name as a string or a Photo object.

        A Photo supplies its resource name, and, when the caller
        passed neither size, one defaulted size from its own
        dimensions under the rule in the place_photo docstring.
        A bare string supplies only the name. A Photo whose
        dimensions are not integers raises ConfigError here,
        before any dimension is compared, because the frozen
        models do not type check their fields at construction.
        Any other type is a ConfigError, raised here before any
        native call.
        """
        if isinstance(value, Photo):
            if isinstance(value.width_px, bool) or not isinstance(
                value.width_px, int
            ):
                rendered, detonation = _guarded_repr(value.width_px)
                _refuse(
                    "a Photo width_px must be an integer, "
                    f"got {rendered}",
                    detonation,
                )
            if isinstance(value.height_px, bool) or not isinstance(
                value.height_px, int
            ):
                rendered, detonation = _guarded_repr(value.height_px)
                _refuse(
                    "a Photo height_px must be an integer, "
                    f"got {rendered}",
                    detonation,
                )
            width = max_width_px
            height = max_height_px
            if width is None and height is None:
                if value.width_px >= 1:
                    width = min(value.width_px, 4800)
                elif value.height_px >= 1:
                    height = min(value.height_px, 4800)
                else:
                    raise ConfigError(
                        "place_photo requires at least one of "
                        "max_width_px and max_height_px. The Photo "
                        "passed carries no usable dimensions to "
                        "default from"
                    )
            return value.name, width, height
        if isinstance(value, str):
            return value, max_width_px, max_height_px
        rendered, detonation = _guarded_repr(value)
        _refuse(
            f"photo_name must be a string or a Photo, got {rendered}",
            detonation,
        )

    @staticmethod
    def _validate_photo_args(
        photo_name: Any,
        max_width_px: Optional[int],
        max_height_px: Optional[int],
        skip_http_redirect: Any,
        context: str,
    ) -> tuple[Optional[int], Optional[int]]:
        """place_photo validation, enforced here before the native
        call: a string name, each dimension in range, at least one
        dimension present, and a real bool for the redirect flag.

        The validated dimensions are returned as the plain ints
        the validator judged, and the caller passes those onward
        to the native call, so the value judged is the value the
        native extraction reads (audit A50-138)."""
        _Base._require_str("photo_name", photo_name, context)
        try:
            width = _Base._validate_int_range(
                "max_width_px", max_width_px, 1, 4800
            )
            height = _Base._validate_int_range(
                "max_height_px", max_height_px, 1, 4800
            )
        except ConfigError as exc:
            raise _Base._with_context(exc, context)
        if width is None and height is None:
            raise ConfigError(
                "place_photo requires at least one of max_width_px "
                "and max_height_px",
                context=context,
            )
        if not isinstance(skip_http_redirect, bool):
            rendered, detonation = _guarded_repr(skip_http_redirect)
            _refuse(
                f"skip_http_redirect must be a bool, got {rendered}",
                detonation,
                context=context,
            )
        return width, height

    @staticmethod
    def _validate_int_range(
        name: str, value: Optional[int], low: int, high: int
    ) -> Optional[int]:
        """Validate an optional integer argument before it reaches the
        core, where a negative or oversized value would otherwise
        escape the typed hierarchy as a bare OverflowError or a
        ValueError carrying one.

        The value is coerced to a plain int inside the guard and
        the plain value is what is judged and returned, the same
        discipline the constructor's cap seat states (audit
        A50-128) and the float seats beside this one follow
        (A50-133). Judging the caller's object would trust its
        comparisons, and a subclass can answer them in range for
        a stored value outside it, so the value judged and the
        value sent could be different values; a coercion that
        raises refuses here with the seat's message instead of
        detonating at the comparison (audit A50-138).
        """
        if value is None:
            return None
        if isinstance(value, bool) or not isinstance(value, int):
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must be an integer between {low} and {high}, "
                f"got {rendered}",
                detonation,
            )
        try:
            converted = int(value)
        except Exception as exc:
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must be an integer between {low} and {high}, "
                f"got {rendered}",
                detonation if detonation is not None else exc,
            )
        if not low <= converted <= high:
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must be an integer between {low} and {high}, "
                f"got {rendered}",
                detonation,
            )
        return converted

    @staticmethod
    def _validate_float_range(
        name: str, value: Optional[float], low: float, high: float
    ) -> Optional[float]:
        """Validate an optional int or float argument, bools
        rejected, NaN and infinity rejected instead of reaching
        the core."""
        if value is None:
            return None
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must be an int or float between {low:g} and "
                f"{high:g}, got {rendered}",
                detonation,
            )
        try:
            converted = float(value)
        except OverflowError:
            # A huge int cannot convert; the range check below
            # refuses it with this seat's message instead of
            # the builtin escaping (audit A50-133).
            converted = math.inf
        except Exception as exc:
            # A caller conversion that raises, a float subclass
            # whose __float__ detonates, refuses with this
            # seat's message and the detonation chained,
            # matching the models layer's whole family catch
            # for the same operation (audit A50-197).
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must be an int or float between {low:g} and "
                f"{high:g}, got {rendered}",
                detonation if detonation is not None else exc,
            )
        if not math.isfinite(converted) or not low <= converted <= high:
            rendered, detonation = _guarded_repr(value)
            _refuse(
                f"{name} must be an int or float between {low:g} and "
                f"{high:g}, got {rendered}",
                detonation,
            )
        return converted

    @staticmethod
    def _convert(
        convert: Callable[[Any], Any],
        data: Any,
        context: str,
        status: Optional[int] = None,
    ):
        """Run a model conversion over a decoded response.

        The model layer is a second decoder; its builtin failures
        (KeyError, TypeError and friends) are translated into
        DecodeError so callers only ever see the typed hierarchy. The
        DecodeError carries the calling method as its context. When
        the caller supplies the HTTP status of the response being
        converted, which the core threads across with the body, a
        conversion failure carries that status too, so a payload the
        Python layer refuses still reports the status it arrived
        with. A PlacesError raised inside a conversion passes
        through untouched, under the one rule everywhere for the
        library's own errors (R55); only non-PlacesError exceptions
        convert. ConfigError needs the arm stated, since its
        deliberate ValueError ancestry would otherwise capture it
        into the builtin translation below (audit A50-225).
        """
        try:
            return convert(data)
        except DecodeError as exc:
            if exc.context is None:
                exc.context = context
            if exc.status_code is None and status is not None:
                exc.status_code = status
            raise
        except PlacesError:
            raise
        except (KeyError, TypeError, ValueError, AttributeError, OverflowError) as exc:
            raise DecodeError(
                f"response failed model conversion: {_safe_repr(exc)}",
                context=context,
                status_code=status,
            ) from exc

    @staticmethod
    def _convert_body(
        convert: Callable[..., Any],
        payload: tuple[dict[str, Any], str, int],
        context: str,
    ):
        """Convert one native JSON result into its public model.

        The native layer returns the typed dict, the response body
        text and the HTTP status as one tuple. Attributes decode
        from the typed dict, and the body is parsed once here and
        handed down as the raw source at every model level, which
        is what makes raw the wire payload verbatim through the
        client. The conversion runs inside the model layer's owned
        decode window, because the client built both sources for
        this call alone and drops them when the call returns.
        """
        def build(data: Any) -> Any:
            typed, body_text, _status = data
            raw = json.loads(body_text)
            with _owned_decode(raw):
                return convert(typed, raw=raw)

        try:
            status = payload[2]
        except (IndexError, TypeError, KeyError):
            # A payload too malformed to carry its status is too
            # malformed for the honest path too. Run it without
            # the status and let the guarded conversion translate
            # the shape into the conversion DecodeError (audit
            # A50-243, the A50-226 pattern at the photo seats).
            return _Base._convert(build, payload, context)
        return _Base._convert(build, payload, context, status=status)

    # Body builders shared by the sync and async method sets.

    @staticmethod
    def _text_search_body(
        query: str,
        *,
        page_token: Optional[str],
        language: Optional[str],
        region: Optional[str],
        rank_preference: Optional[str],
        open_now: Optional[bool],
        price_levels: Optional[Iterable[str]],
        strict_type_filtering: Optional[bool],
        included_type: Optional[str],
        location_bias: Optional[Mapping[str, Any]],
        location_restriction: Optional[Mapping[str, Any]],
        page_size: Optional[int] = None,
        min_rating: Optional[float] = None,
        ev_options: Optional[Mapping[str, Any]] = None,
        search_along_route: Optional[Mapping[str, Any]] = None,
        routing_parameters: Optional[Mapping[str, Any]] = None,
        include_pure_service_area_businesses: Optional[bool] = None,
        include_future_opening_businesses: Optional[bool] = None,
    ) -> dict[str, Any]:
        return _drop_none(
            {
                "textQuery": query,
                "pageToken": _validate_code_string("page_token", page_token),
                "languageCode": _validate_code_string("language", language),
                "regionCode": _validate_code_string("region", region),
                "rankPreference": _validate_code_string(
                    "rank_preference", rank_preference
                ),
                "openNow": _validate_bool("open_now", open_now),
                "priceLevels": _string_list("price_levels", price_levels),
                "strictTypeFiltering": _validate_bool(
                    "strict_type_filtering", strict_type_filtering
                ),
                "includedType": _validate_code_string(
                    "included_type", included_type
                ),
                "locationBias": _location_body(location_bias, "location_bias"),
                "locationRestriction": _location_body(
                    location_restriction, "location_restriction"
                ),
                "pageSize": _Base._validate_int_range(
                    "page_size", page_size, 1, 20
                ),
                "minRating": _Base._validate_float_range(
                    "min_rating", min_rating, 0, 5
                ),
                "evOptions": _mapping_body("ev_options", ev_options),
                "searchAlongRouteParameters": _mapping_body(
                    "search_along_route", search_along_route
                ),
                "routingParameters": _routing_body(routing_parameters),
                "includePureServiceAreaBusinesses": _validate_bool(
                    "include_pure_service_area_businesses",
                    include_pure_service_area_businesses,
                ),
                "includeFutureOpeningBusinesses": _validate_bool(
                    "include_future_opening_businesses",
                    include_future_opening_businesses,
                ),
            }
        )

    @staticmethod
    def _nearby_search_body(
        location: LatLng | tuple[float, float] | list[float] | Mapping[str, Any],
        radius_m: float,
        *,
        included_types: Optional[Iterable[str]],
        excluded_types: Optional[Iterable[str]],
        max_results: Optional[int],
        language: Optional[str],
        region: Optional[str],
        rank_preference: Optional[str],
        included_primary_types: Optional[Iterable[str]] = None,
        excluded_primary_types: Optional[Iterable[str]] = None,
        routing_parameters: Optional[Mapping[str, Any]] = None,
        include_future_opening_businesses: Optional[bool] = None,
    ) -> dict[str, Any]:
        return _drop_none(
            {
                "locationRestriction": _circle_body(location, radius_m),
                "includedTypes": _string_list(
                    "included_types", included_types, max_items=50
                ),
                "excludedTypes": _string_list(
                    "excluded_types", excluded_types, max_items=50
                ),
                "includedPrimaryTypes": _string_list(
                    "included_primary_types",
                    included_primary_types,
                    max_items=50,
                ),
                "excludedPrimaryTypes": _string_list(
                    "excluded_primary_types",
                    excluded_primary_types,
                    max_items=50,
                ),
                "maxResultCount": _Base._validate_int_range(
                    "max_results", max_results, 1, 20
                ),
                "languageCode": _validate_code_string("language", language),
                "regionCode": _validate_code_string("region", region),
                "rankPreference": _validate_code_string(
                    "rank_preference", rank_preference
                ),
                "routingParameters": _routing_body(routing_parameters),
                "includeFutureOpeningBusinesses": _validate_bool(
                    "include_future_opening_businesses",
                    include_future_opening_businesses,
                ),
            }
        )

    @staticmethod
    def _autocomplete_body(
        input_text: str,
        *,
        language: Optional[str],
        region: Optional[str],
        session_token: Optional[str | SessionToken],
        included_region_codes: Optional[Iterable[str]],
        include_query_predictions: Optional[bool],
        location_bias: Optional[Mapping[str, Any]],
        location_restriction: Optional[Mapping[str, Any]],
        origin: Optional[
            LatLng | tuple[float, float] | list[float] | Mapping[str, Any]
        ] = None,
        input_offset: Optional[int] = None,
        included_primary_types: Optional[Iterable[str]] = None,
        include_pure_service_area_businesses: Optional[bool] = None,
        include_future_opening_businesses: Optional[bool] = None,
    ) -> dict[str, Any]:
        primary_types = _string_list(
            "included_primary_types",
            included_primary_types,
            max_items=5,
        )
        if (
            primary_types is not None
            and len(primary_types) > 1
            and any(
                item in (COLLECTION_CITIES, COLLECTION_REGIONS)
                for item in primary_types
            )
        ):
            # The types module states the rule the wire enforces:
            # a collection is not a type and may appear only as the
            # sole primary type value, never mixed (R20-F02).
            raise ConfigError(
                "included_primary_types may carry a collection "
                f"such as {COLLECTION_CITIES} or {COLLECTION_REGIONS} "
                "only as its sole value"
            )
        return _drop_none(
            {
                "input": input_text,
                "languageCode": _validate_code_string("language", language),
                "regionCode": _validate_code_string("region", region),
                "sessionToken": _coerce_session_token(session_token),
                "includedRegionCodes": _string_list(
                    "included_region_codes", included_region_codes
                ),
                "includeQueryPredictions": _validate_bool(
                    "include_query_predictions", include_query_predictions
                ),
                "locationBias": _location_body(location_bias, "location_bias"),
                "locationRestriction": _location_body(
                    location_restriction, "location_restriction"
                ),
                "origin": (
                    _validate_lat_lng(origin, "origin")
                    if origin is not None
                    else None
                ),
                "inputOffset": _Base._validate_int_range(
                    "input_offset", input_offset, 0, 2**31 - 1
                ),
                "includedPrimaryTypes": primary_types,
                "includePureServiceAreaBusinesses": _validate_bool(
                    "include_pure_service_area_businesses",
                    include_pure_service_area_businesses,
                ),
                "includeFutureOpeningBusinesses": _validate_bool(
                    "include_future_opening_businesses",
                    include_future_opening_businesses,
                ),
            }
        )


class Client(_Base):
    """Blocking client for the Places API (New).

    >>> client = Client("YOUR_API_KEY")
    >>> result = client.text_search("pizza in New York")
    >>> result.places[0].display_text
    '...'

    ``base_url`` overrides the API root, which is how the test suite points
    the client at a local stub server. Left unset it defaults to the
    Places API root, https://places.googleapis.com/v1. ``timeout`` is
    per request, in seconds, defaults to 10 seconds, and may be at most
    3600; anything else about it (zero,
    negative, non-finite, a boolean, a non-number) is a ``ConfigError``.
    ``max_response_bytes`` caps the successful response body size in
    bytes and defaults to 32 MiB, while error bodies keep a fixed
    limit of their own; a value that is not a positive int is a
    ``ConfigError``.
    The key argument may be omitted or passed as None, in which case
    the client reads the ``PLACEKIT_API_KEY`` environment variable,
    and construction raises ``ConfigError`` when neither is present.

    Concurrency and lifecycle. One client may be shared across
    threads, and calls on it run concurrently, each returning its
    own result. ``close()`` gates later calls with ``ConfigError``
    and neither cancels nor waits for calls already in flight. Each
    client holds its own connection pool, and every client in a
    process shares one Tokio runtime that lives for the life of the
    process. A process may fork after using the client, and calls
    in the child work because the bindings rebuild their runtime
    and client state for the child process. The module does not
    load under subinterpreters.
    """

    def __init__(
        self,
        api_key: Optional[str] = None,
        *,
        base_url: Optional[str] = None,
        timeout: Optional[float] = None,
        max_response_bytes: Optional[int] = None,
        language: Optional[str] = None,
        region: Optional[str] = None,
        proxy: Optional[str] = None,
        retry: Optional[RetryPolicy] = None,
        on_request: Optional[Callable[[RequestEvent], Any]] = None,
        allow_in_event_loop: bool = False,
    ) -> None:
        if not isinstance(allow_in_event_loop, bool):
            raise ConfigError(
                "allow_in_event_loop must be a bool, "
                f"got {_safe_repr(allow_in_event_loop)}",
                context="client construction",
            )
        super().__init__(
            api_key,
            base_url=base_url,
            timeout=timeout,
            max_response_bytes=max_response_bytes,
            language=language,
            region=region,
            proxy=proxy,
            retry=retry,
            on_request=on_request,
        )
        self._allow_in_event_loop = allow_in_event_loop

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
        """Search for places matching a free-form query.

        ``rank_preference`` is ``"RELEVANCE"`` or ``"DISTANCE"``.
        ``price_levels`` takes API values such as ``"PRICE_LEVEL_MODERATE"``.
        ``page_size`` caps how many results one page carries (1 to 20).
        ``min_rating``
        filters out places rated below it (0 to 5). ``ev_options`` and
        ``search_along_route`` take the API's camelCase dict shapes.
        ``routing_parameters`` takes a dict whose ``origin`` may be a
        ``LatLng``, a ``(latitude, longitude)`` tuple or list, or a
        latitude and longitude mapping. The dict shaped parameters
        (``location_bias``, ``location_restriction``, ``ev_options``,
        ``search_along_route`` and ``routing_parameters``) accept any
        mapping, not only a dict. ``timeout`` overrides the client
        timeout for this call in seconds.
        """
        inner = self._ensure_open("text_search")
        self._check_no_running_loop("text_search")
        try:
            self._require_str("query", query, "text_search")
            eff_language = self._default_language if language is None else language
            eff_region = self._default_region if region is None else region
            body = self._text_search_body(
                query,
                page_token=page_token,
                language=eff_language,
                region=eff_region,
                rank_preference=rank_preference,
                open_now=open_now,
                price_levels=price_levels,
                strict_type_filtering=strict_type_filtering,
                included_type=included_type,
                location_bias=location_bias,
                location_restriction=location_restriction,
                page_size=page_size,
                min_rating=min_rating,
                ev_options=ev_options,
                search_along_route=search_along_route,
                routing_parameters=routing_parameters,
                include_pure_service_area_businesses=(
                    include_pure_service_area_businesses
                ),
                include_future_opening_businesses=include_future_opening_businesses,
            )
            fields_list = normalize_fields(fields)
            call_timeout = self._validate_positive_timeout(timeout, "text_search")
        except ConfigError as exc:
            raise self._with_context(exc, "text_search")
        except Exception as exc:
            raise self._invalid_arguments("text_search", exc) from exc
        data = self._run_sync_call(
            "text_search",
            _effective_field_mask("text_search", fields_list),
            "text_search",
            lambda: inner.text_search_with_meta(body, fields_list, call_timeout),
        )
        return self._convert_body(TextSearchResult.from_api, data, "text_search")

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
        """Search for places around ``location`` within ``radius_m`` meters.

        ``location`` may be a ``LatLng``, a ``(latitude, longitude)``
        tuple or list, or a latitude and longitude mapping.
        ``rank_preference`` is ``"DISTANCE"`` or ``"POPULARITY"``.
        The type filters take up to 50 place types each, and a type
        listed in both an included and an excluded filter is an
        error at the API. The stated limits are enforced locally;
        a longer list raises ``ConfigError`` before any request.
        ``routing_parameters`` accepts any mapping, and its
        ``origin`` takes the same coordinate shapes as ``location``.
        ``timeout`` overrides the client timeout for this call in seconds.
        """
        inner = self._ensure_open("nearby_search")
        self._check_no_running_loop("nearby_search")
        try:
            eff_language = self._default_language if language is None else language
            eff_region = self._default_region if region is None else region
            body = self._nearby_search_body(
                location,
                radius_m,
                included_types=included_types,
                excluded_types=excluded_types,
                max_results=max_results,
                language=eff_language,
                region=eff_region,
                rank_preference=rank_preference,
                included_primary_types=included_primary_types,
                excluded_primary_types=excluded_primary_types,
                routing_parameters=routing_parameters,
                include_future_opening_businesses=include_future_opening_businesses,
            )
            fields_list = normalize_fields(fields)
            call_timeout = self._validate_positive_timeout(timeout, "nearby_search")
        except ConfigError as exc:
            raise self._with_context(exc, "nearby_search")
        except Exception as exc:
            raise self._invalid_arguments("nearby_search", exc) from exc
        data = self._run_sync_call(
            "nearby_search",
            _effective_field_mask("nearby_search", fields_list),
            "nearby_search",
            lambda: inner.nearby_search_with_meta(body, fields_list, call_timeout),
        )
        return self._convert_body(NearbySearchResult.from_api, data, "nearby_search")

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
        """Fetch full details for one place id.

        ``place_id`` may be a place id string, a ``Place`` from a
        search result, or a ``PlacePrediction`` from autocomplete.
        The call is a new billed request, billed at the Place
        Details default tier when ``fields`` is omitted, and it
        returns a new ``Place``. The object passed in is never
        mutated, and rebinding is the intended pattern, written
        ``place = client.place_details(place)``. The returned
        ``Place`` carries the details payload on its own ``raw``,
        and fields that only exist in a search payload raw do not
        carry over. After an autocomplete call, pass the same
        ``session_token`` so the upgrade closes the billing
        session. Any field a narrower custom ``fields`` mask omits
        still reads as not returned on the result, in the sense
        the models documentation defines for unreturned
        attributes.
        """
        inner = self._ensure_open("place_details")
        self._check_no_running_loop("place_details")
        try:
            resolved_id = self._resolve_place_id(place_id)
            resolved_id = _validate_code_string("place_id", resolved_id)
            context = f"place_details place_id={resolved_id}"
        except ConfigError as exc:
            raise self._with_context(exc, "place_details")
        except Exception as exc:
            raise self._invalid_arguments("place_details", exc) from exc
        try:
            eff_language = _validate_code_string(
                "language", self._default_language if language is None else language
            )
            eff_region = _validate_code_string(
                "region", self._default_region if region is None else region
            )
            resolved_token = _coerce_session_token(session_token)
            fields_list = normalize_fields(fields)
            call_timeout = self._validate_positive_timeout(timeout, context)
        except ConfigError as exc:
            raise self._with_context(exc, context)
        except Exception as exc:
            raise self._invalid_arguments(context, exc) from exc
        data = self._run_sync_call(
            "place_details",
            _effective_field_mask("place_details", fields_list),
            context,
            lambda: inner.place_details_with_meta(
                resolved_id,
                fields_list,
                eff_language,
                eff_region,
                resolved_token,
                call_timeout,
            ),
        )
        return self._convert_body(Place.from_api, data, context)

    def current_place_id(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        timeout: Optional[float] = None,
    ) -> str:
        """Resolve a place id to its canonical active id via an IDs-Only lookup.

        Requests only ``id`` and ``movedPlaceId``, returning
        ``place.moved_place_id`` when present and ``place.id`` otherwise.
        """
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
        """Get place predictions for partial input text.

        Pass ``origin`` (a ``LatLng``, a ``(latitude, longitude)``
        tuple or list, or a latitude and longitude mapping) to get
        ``distance_meters`` on predictions; without an
        origin the API returns no distances. ``included_primary_types``
        takes up to 5 place types, or the single collection ``(cities)``
        or ``(regions)`` standing alone. The stated limit is enforced
        locally; a longer list, or a collection mixed with other
        values, raises ``ConfigError`` before any request.
        ``location_bias`` and ``location_restriction`` accept any
        mapping. A ``fields``
        mask is optional on this endpoint. Unlike the search and
        details calls it has no curated default, so omitting it
        sends no field mask and the API default field set governs.
        ``timeout`` overrides the client timeout for this call in seconds.
        """
        inner = self._ensure_open("autocomplete")
        self._check_no_running_loop("autocomplete")
        try:
            self._require_str("input_text", input_text, "autocomplete")
            eff_language = self._default_language if language is None else language
            eff_region = self._default_region if region is None else region
            body = self._autocomplete_body(
                input_text,
                language=eff_language,
                region=eff_region,
                session_token=session_token,
                included_region_codes=included_region_codes,
                include_query_predictions=include_query_predictions,
                location_bias=location_bias,
                location_restriction=location_restriction,
                origin=origin,
                input_offset=input_offset,
                included_primary_types=included_primary_types,
                include_pure_service_area_businesses=(
                    include_pure_service_area_businesses
                ),
                include_future_opening_businesses=include_future_opening_businesses,
            )
            fields_list = normalize_fields(fields)
            call_timeout = self._validate_positive_timeout(timeout, "autocomplete")
        except ConfigError as exc:
            raise self._with_context(exc, "autocomplete")
        except Exception as exc:
            raise self._invalid_arguments("autocomplete", exc) from exc
        data = self._run_sync_call(
            "autocomplete",
            _effective_field_mask("autocomplete", fields_list),
            "autocomplete",
            lambda: inner.autocomplete_with_meta(body, fields_list, call_timeout),
        )
        return self._convert_body(AutocompleteResult.from_api, data, "autocomplete")

    def place_photo(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        skip_http_redirect: bool = False,
        timeout: Optional[float] = None,
    ) -> PhotoMedia | PhotoUriResult:
        """Download a photo by its resource name.

        ``photo_name`` comes from ``Place.photos[i].name``. At least one of
        ``max_width_px`` and ``max_height_px`` is required (each 1 to 4800).

        A ``Photo`` object from ``Place.photos`` may be passed
        instead of its name. With a ``Photo`` and neither size
        argument, one size defaults from the photo itself. The
        width becomes the photo native width capped at 4800, or
        the height when the photo carries no width. A native width
        can be large, so a caller who wants a thumbnail must pass
        a size. Passing either size argument switches the
        defaulting off and uses the sizes exactly as given. A bare
        name carries no dimensions, so nothing can default from
        it and the at least one size rule above stands for names.

        By default this follows the endpoint's redirect and returns a
        ``PhotoMedia`` with the image bytes. With
        ``skip_http_redirect=True`` it returns a ``PhotoUriResult``
        carrying the photo's short lived URI instead, with the full
        JSON form the endpoint returned preserved on its ``raw``.
        The redirect behaviour is the same for both argument
        shapes, and a URI form result carries the photo name on
        its ``name`` attribute. ``timeout`` overrides the client timeout
        for this call in seconds.
        """
        inner = self._ensure_open("place_photo")
        self._check_no_running_loop("place_photo")
        try:
            name, width, height = self._resolve_photo_args(
                photo_name, max_width_px, max_height_px
            )
            name = _validate_code_string("photo_name", name)
            context = f"place_photo name={name}"
            width, height = self._validate_photo_args(
                name, width, height, skip_http_redirect, context
            )
            call_timeout = self._validate_positive_timeout(timeout, context)
        except ConfigError as exc:
            raise self._with_context(exc, "place_photo")
        except Exception as exc:
            raise self._invalid_arguments("place_photo", exc) from exc
        tagged = self._run_sync_call(
            "place_photo",
            None,
            context,
            lambda: inner.place_photo_with_meta(
                name, width, height, skip_http_redirect, call_timeout
            ),
        )
        try:
            status = tagged[3]
        except IndexError:
            # A tuple too short to carry its status is too short
            # for the guarded conversion too. Run it without the
            # status and let the guard translate the malformed
            # shape into the conversion DecodeError (audit A50-226).
            return self._convert(_photo_result, tagged, context)
        return self._convert(_photo_result, tagged, context, status=status)

    def place_photo_uri(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        timeout: Optional[float] = None,
    ) -> PhotoUriResult:
        """Resolve a photo reference to its temporary URI without downloading bytes."""
        result = self.place_photo(
            photo_name,
            max_width_px=max_width_px,
            max_height_px=max_height_px,
            skip_http_redirect=True,
            timeout=timeout,
        )
        if not isinstance(result, PhotoUriResult):
            raise DecodeError(
                f"expected PhotoUriResult from place_photo_uri, got {type(result).__name__}",
                context="place_photo_uri",
            )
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
        """Download multiple photos concurrently under a bounded concurrency limit."""
        inner = self._ensure_open("place_photos")
        self._check_no_running_loop("place_photos")
        try:
            if isinstance(photos, (str, bytes)):
                rendered, detonation = _guarded_repr(photos)
                _refuse(
                    f"photos must be an iterable of Photo or str, got {rendered}",
                    detonation,
                )
            concurrency = self._validate_int_range(
                "max_concurrency", max_concurrency, 1, 32
            )
            assert concurrency is not None
            call_timeout = self._validate_positive_timeout(timeout, "place_photos")
            photo_list = _materialize_bounded(
                "photos", photos, MAX_MATERIALIZED_ITEMS
            )
            items: list[tuple[str, Optional[int], Optional[int]]] = []
            for item in photo_list:
                name, width, height = self._resolve_photo_args(
                    item, max_width_px, max_height_px
                )
                name = _validate_code_string("photo_name", name)
                width, height = self._validate_photo_args(
                    name, width, height, False, "place_photos"
                )
                assert name is not None
                items.append((name, width, height))
        except ConfigError as exc:
            raise self._with_context(exc, "place_photos")
        except Exception as exc:
            raise self._invalid_arguments("place_photos", exc) from exc
        if not items:
            return []
        raw_results = self._run_sync_call(
            "place_photo",
            None,
            "place_photos",
            lambda: inner.place_photos_batch(items, concurrency, call_timeout),
        )
        out: list[PhotoMedia] = []
        for idx, entry in enumerate(raw_results):
            name = items[idx][0]
            context = f"place_photos name={name}"
            if isinstance(entry, tuple) and len(entry) == 6:
                tag, first, second, status, request_id, latency_ms = entry
                self._emit_sync_hook(
                    RequestEvent(
                        endpoint="place_photo",
                        field_mask=None,
                        status=status,
                        google_status=None,
                        latency_ms=latency_ms,
                        request_id=request_id,
                        attempt=1,
                        error=None,
                    )
                )
                media = self._convert(
                    _photo_result, (tag, first, second, status), context, status=status
                )
            else:
                media = self._convert(_photo_result, entry, context)
            if not isinstance(media, PhotoMedia):
                raise DecodeError(
                    f"expected PhotoMedia from place_photos, got {type(media).__name__}",
                    context=context,
                )
            out.append(media)
        return out

    def __enter__(self) -> "Client":
        return self

    def __exit__(self, exc_type: object, exc_value: object, traceback: object) -> None:
        self.close()


# -- Async call completion -------------------------------------------------
#
# The native async methods start a call on the process runtime and
# return a handle to it. The handle completes into Rust state only.
# Awaiting a call therefore goes through the pump below, which polls
# the handles pending on the running loop from the loop thread and
# delivers each finished result to the future awaiting it. Every
# Python object for a call is built and collected on Python threads,
# and no runtime worker thread ever touches one (Round 30).

#: Poll delays in seconds while calls are pending on a loop. The
#: chain starts immediate and settles at the final four millisecond
#: step, so a fast call is collected within a millisecond or two and
#: a slow wire call costs only cheap flag checks while it runs.
_PUMP_DELAYS = (0.0, 0.0005, 0.001, 0.002, 0.004)


class _LoopPump:
    """The native calls pending on one event loop.

    A timer chain armed only while calls are pending polls their
    handles and completes the futures awaiting them. A future that
    settles any other way, above all by cancellation, drops its
    entry here, and a cancellation also aborts the native call so
    the wire request dies with the task that owned it.

    The loop itself is reached through a weak reference. The
    registry keys pumps by loop in a weak key dictionary so an
    entry dies with its loop, and a pump holding its loop strongly
    would keep its own key alive forever and defeat that lifetime.
    A poll only ever runs on its own loop and registration only
    happens from a coroutine running on one, so the reference is
    alive at every real use. The chain simply stops if it is not.

    The same discipline covers what the pump holds while a call
    is in flight. A pending future is held by weak reference,
    because a future holds its loop strongly and a strong entry
    here would keep the key alive for as long as the call ran,
    and the poll timer is held the same way, because a timer
    handle holds its loop too. A poll that finds its future gone
    drops the entry and aborts the call, as a cancellation does,
    so an abandoned call keeps neither its loop nor itself alive.
    """

    __slots__ = ("loop_ref", "pending", "timer", "step")

    def __init__(self, loop: asyncio.AbstractEventLoop) -> None:
        self.loop_ref: weakref.ReferenceType[asyncio.AbstractEventLoop] = (
            weakref.ref(loop)
        )
        self.pending: dict[
            object, tuple[Any, weakref.ReferenceType[asyncio.Future[Any]]]
        ] = {}
        self.timer: Optional[weakref.ReferenceType[asyncio.Handle]] = None
        self.step = 0

    def add(self, handle: Any, future: asyncio.Future[Any]) -> None:
        token = object()
        self.pending[token] = (handle, weakref.ref(future))

        def settled(done: asyncio.Future[Any], _token: object = token) -> None:
            self.pending.pop(_token, None)
            if done.cancelled():
                handle.abort()

        future.add_done_callback(settled)
        self._kick()

    def _kick(self) -> None:
        loop = self.loop_ref()
        if loop is None:
            return
        disarmed = self.timer is None or self.timer() is None
        if disarmed and self.pending and not loop.is_closed():
            self.timer = weakref.ref(loop.call_soon(self._poll))

    def _poll(self) -> None:
        self.timer = None
        loop = self.loop_ref()
        if loop is None:
            self.step = 0
            return
        if not self.pending:
            self.step = 0
            return
        delivered = False
        # The re-arm sits in the finally, so a raise escaping the
        # delivery loop cannot starve the calls still pending on
        # this loop. The raise itself still propagates to the
        # loop's exception handler, exactly as before.
        try:
            for token, (handle, future_ref) in list(self.pending.items()):
                future = future_ref()
                if future is None:
                    self.pending.pop(token, None)
                    handle.abort()
                    continue
                if future.done():
                    self.pending.pop(token, None)
                    continue
                if not handle.is_done():
                    continue
                self.pending.pop(token, None)
                delivered = True
                try:
                    value = handle.take_result()
                except BaseException as exc:
                    future.set_exception(exc)
                else:
                    future.set_result(value)
        finally:
            if delivered:
                self.step = 0
            if self.pending and not loop.is_closed():
                delay = _PUMP_DELAYS[min(self.step, len(_PUMP_DELAYS) - 1)]
                self.step += 1
                self.timer = weakref.ref(loop.call_later(delay, self._poll))


_PUMPS: weakref.WeakKeyDictionary[asyncio.AbstractEventLoop, _LoopPump] = (
    weakref.WeakKeyDictionary()
)


def _pump_for(loop: asyncio.AbstractEventLoop) -> _LoopPump:
    pump = _PUMPS.get(loop)
    if pump is None:
        pump = _LoopPump(loop)
        _PUMPS[loop] = pump
    return pump


async def _await_native(handle: Any) -> Any:
    """Await one native call handle and return its result tuple.

    The stored error of a failed call raises here as the native
    PlacesError, so callers translate it exactly as before.
    """
    loop = asyncio.get_running_loop()
    future: asyncio.Future[Any] = loop.create_future()
    _pump_for(loop).add(handle, future)
    return await future


class AsyncClient(_Base):
    """Async client for the Places API (New), with Client's method set.

    >>> client = AsyncClient("YOUR_API_KEY")
    >>> result = await client.text_search("pizza in New York")

    ``base_url`` overrides the API root, which is how the test suite points
    the client at a local stub server. Left unset it defaults to the
    Places API root, https://places.googleapis.com/v1. ``timeout`` is
    per request, in seconds, defaults to 10 seconds, and may be at most
    3600; anything else about it (zero,
    negative, non-finite, a boolean, a non-number) is a ``ConfigError``.
    ``max_response_bytes`` caps the successful response body size in
    bytes and defaults to 32 MiB, while error bodies keep a fixed
    limit of their own; a value that is not a positive int is a
    ``ConfigError``.
    Argument validation fires when a call is awaited, not when the
    coroutine object is created, because an async method's body only
    runs on await (A21). A ``ConfigError`` for bad arguments
    therefore surfaces at the ``await``, unlike the sync client,
    where it surfaces at the call itself. The key argument may be
    omitted or passed as None, in which case the client reads the
    ``PLACEKIT_API_KEY`` environment variable, and construction
    raises ``ConfigError`` when neither is present.

    Concurrency and lifecycle. One client may be shared across
    tasks and used from more than one event loop. Cancelling a task
    that is awaiting a call drops the wire request and leaves the
    client fully usable for later calls. ``close()`` gates later
    calls with ``ConfigError`` and neither cancels nor waits for
    calls already in flight. Each client holds its own connection
    pool, and every client in a process shares one Tokio runtime
    that lives for the life of the process. A process may fork
    after using the client, and calls in the child work because
    the bindings rebuild their runtime and client state for the
    child process. The module does not load under subinterpreters.
    """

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
        """Async version of ``Client.text_search``.

        ``rank_preference`` is ``"RELEVANCE"`` or ``"DISTANCE"``.
        ``price_levels`` takes API values such as ``"PRICE_LEVEL_MODERATE"``.
        ``page_size`` caps how many results one page carries (1 to 20).
        ``min_rating``
        filters out places rated below it (0 to 5). ``ev_options`` and
        ``search_along_route`` take the API's camelCase dict shapes.
        ``routing_parameters`` takes a dict whose ``origin`` may be a
        ``LatLng``, a ``(latitude, longitude)`` tuple or list, or a
        latitude and longitude mapping. The dict shaped parameters
        (``location_bias``, ``location_restriction``, ``ev_options``,
        ``search_along_route`` and ``routing_parameters``) accept any
        mapping, not only a dict. ``timeout`` overrides the client
        timeout for this call in seconds.
        """
        inner = self._ensure_open("text_search")
        try:
            self._require_str("query", query, "text_search")
            eff_language = self._default_language if language is None else language
            eff_region = self._default_region if region is None else region
            body = self._text_search_body(
                query,
                page_token=page_token,
                language=eff_language,
                region=eff_region,
                rank_preference=rank_preference,
                open_now=open_now,
                price_levels=price_levels,
                strict_type_filtering=strict_type_filtering,
                included_type=included_type,
                location_bias=location_bias,
                location_restriction=location_restriction,
                page_size=page_size,
                min_rating=min_rating,
                ev_options=ev_options,
                search_along_route=search_along_route,
                routing_parameters=routing_parameters,
                include_pure_service_area_businesses=(
                    include_pure_service_area_businesses
                ),
                include_future_opening_businesses=include_future_opening_businesses,
            )
            fields_list = normalize_fields(fields)
            call_timeout = self._validate_positive_timeout(timeout, "text_search")
        except ConfigError as exc:
            raise self._with_context(exc, "text_search")
        except Exception as exc:
            raise self._invalid_arguments("text_search", exc) from exc
        data = await self._run_async_call(
            "text_search",
            _effective_field_mask("text_search", fields_list),
            "text_search",
            lambda: inner.text_search_async_with_meta(body, fields_list, call_timeout)
            if hasattr(inner, "text_search_async_with_meta")
            else inner.text_search_with_meta_async(body, fields_list, call_timeout),
        )
        return self._convert_body(TextSearchResult.from_api, data, "text_search")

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
        """Async version of ``Client.nearby_search``.

        ``location`` may be a ``LatLng``, a ``(latitude, longitude)``
        tuple or list, or a latitude and longitude mapping.
        ``rank_preference`` is ``"DISTANCE"`` or ``"POPULARITY"``.
        The type filters take up to 50 place types each, and a type
        listed in both an included and an excluded filter is an
        error at the API. The stated limits are enforced locally;
        a longer list raises ``ConfigError`` before any request.
        ``routing_parameters`` accepts any mapping, and its
        ``origin`` takes the same coordinate shapes as ``location``.
        ``timeout`` overrides the client timeout for this call in seconds.
        """
        inner = self._ensure_open("nearby_search")
        try:
            eff_language = self._default_language if language is None else language
            eff_region = self._default_region if region is None else region
            body = self._nearby_search_body(
                location,
                radius_m,
                included_types=included_types,
                excluded_types=excluded_types,
                max_results=max_results,
                language=eff_language,
                region=eff_region,
                rank_preference=rank_preference,
                included_primary_types=included_primary_types,
                excluded_primary_types=excluded_primary_types,
                routing_parameters=routing_parameters,
                include_future_opening_businesses=include_future_opening_businesses,
            )
            fields_list = normalize_fields(fields)
            call_timeout = self._validate_positive_timeout(timeout, "nearby_search")
        except ConfigError as exc:
            raise self._with_context(exc, "nearby_search")
        except Exception as exc:
            raise self._invalid_arguments("nearby_search", exc) from exc
        data = await self._run_async_call(
            "nearby_search",
            _effective_field_mask("nearby_search", fields_list),
            "nearby_search",
            lambda: inner.nearby_search_with_meta_async(body, fields_list, call_timeout),
        )
        return self._convert_body(NearbySearchResult.from_api, data, "nearby_search")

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
        """Async version of ``Client.place_details``.

        ``place_id`` may be a place id string, a ``Place`` from a
        search result, or a ``PlacePrediction`` from autocomplete.
        The call is a new billed request, billed at the Place
        Details default tier when ``fields`` is omitted, and it
        returns a new ``Place``. The object passed in is never
        mutated, and rebinding is the intended pattern, written
        ``place = await client.place_details(place)``. The returned
        ``Place`` carries the details payload on its own ``raw``,
        and fields that only exist in a search payload raw do not
        carry over. After an autocomplete call, pass the same
        ``session_token`` so the upgrade closes the billing
        session. Any field a narrower custom ``fields`` mask omits
        still reads as not returned on the result, in the sense
        the models documentation defines for unreturned
        attributes.
        """
        inner = self._ensure_open("place_details")
        try:
            resolved_id = self._resolve_place_id(place_id)
            resolved_id = _validate_code_string("place_id", resolved_id)
            context = f"place_details place_id={resolved_id}"
        except ConfigError as exc:
            raise self._with_context(exc, "place_details")
        except Exception as exc:
            raise self._invalid_arguments("place_details", exc) from exc
        try:
            eff_language = _validate_code_string(
                "language", self._default_language if language is None else language
            )
            eff_region = _validate_code_string(
                "region", self._default_region if region is None else region
            )
            resolved_token = _coerce_session_token(session_token)
            fields_list = normalize_fields(fields)
            call_timeout = self._validate_positive_timeout(timeout, context)
        except ConfigError as exc:
            raise self._with_context(exc, context)
        except Exception as exc:
            raise self._invalid_arguments(context, exc) from exc
        data = await self._run_async_call(
            "place_details",
            _effective_field_mask("place_details", fields_list),
            context,
            lambda: inner.place_details_with_meta_async(
                resolved_id,
                fields_list,
                eff_language,
                eff_region,
                resolved_token,
                call_timeout,
            ),
        )
        return self._convert_body(Place.from_api, data, context)

    async def current_place_id(
        self,
        place_id: str | Place | PlacePrediction,
        *,
        timeout: Optional[float] = None,
    ) -> str:
        """Async version of ``Client.current_place_id``."""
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
        """Async version of ``Client.autocomplete``.

        Pass ``origin`` (a ``LatLng``, a ``(latitude, longitude)``
        tuple or list, or a latitude and longitude mapping) to get
        ``distance_meters`` on predictions; without an
        origin the API returns no distances. ``included_primary_types``
        takes up to 5 place types, or the single collection ``(cities)``
        or ``(regions)`` standing alone. The stated limit is enforced
        locally; a longer list, or a collection mixed with other
        values, raises ``ConfigError`` before any request.
        ``location_bias`` and ``location_restriction`` accept any
        mapping. A ``fields``
        mask is optional on this endpoint. Unlike the search and
        details calls it has no curated default, so omitting it
        sends no field mask and the API default field set governs.
        ``timeout`` overrides the client timeout for this call in seconds.
        """
        inner = self._ensure_open("autocomplete")
        try:
            self._require_str("input_text", input_text, "autocomplete")
            eff_language = self._default_language if language is None else language
            eff_region = self._default_region if region is None else region
            body = self._autocomplete_body(
                input_text,
                language=eff_language,
                region=eff_region,
                session_token=session_token,
                included_region_codes=included_region_codes,
                include_query_predictions=include_query_predictions,
                location_bias=location_bias,
                location_restriction=location_restriction,
                origin=origin,
                input_offset=input_offset,
                included_primary_types=included_primary_types,
                include_pure_service_area_businesses=(
                    include_pure_service_area_businesses
                ),
                include_future_opening_businesses=include_future_opening_businesses,
            )
            fields_list = normalize_fields(fields)
            call_timeout = self._validate_positive_timeout(timeout, "autocomplete")
        except ConfigError as exc:
            raise self._with_context(exc, "autocomplete")
        except Exception as exc:
            raise self._invalid_arguments("autocomplete", exc) from exc
        data = await self._run_async_call(
            "autocomplete",
            _effective_field_mask("autocomplete", fields_list),
            "autocomplete",
            lambda: inner.autocomplete_with_meta_async(body, fields_list, call_timeout),
        )
        return self._convert_body(AutocompleteResult.from_api, data, "autocomplete")

    async def place_photo(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        skip_http_redirect: bool = False,
        timeout: Optional[float] = None,
    ) -> PhotoMedia | PhotoUriResult:
        """Async version of ``Client.place_photo``.

        Download a photo by its resource name.

        ``photo_name`` comes from ``Place.photos[i].name``. At least one of
        ``max_width_px`` and ``max_height_px`` is required (each 1 to 4800).

        A ``Photo`` object from ``Place.photos`` may be passed
        instead of its name. With a ``Photo`` and neither size
        argument, one size defaults from the photo itself. The
        width becomes the photo native width capped at 4800, or
        the height when the photo carries no width. A native width
        can be large, so a caller who wants a thumbnail must pass
        a size. Passing either size argument switches the
        defaulting off and uses the sizes exactly as given. A bare
        name carries no dimensions, so nothing can default from
        it and the at least one size rule above stands for names.

        By default awaiting this follows the endpoint's redirect and returns a
        ``PhotoMedia`` with the image bytes. With
        ``skip_http_redirect=True`` it returns a ``PhotoUriResult``
        carrying the photo's short lived URI instead, with the full
        JSON form the endpoint returned preserved on its ``raw``.
        The redirect behaviour is the same for both argument
        shapes, and a URI form result carries the photo name on
        its ``name`` attribute. ``timeout`` overrides the client timeout
        for this call in seconds.
        """
        inner = self._ensure_open("place_photo")
        try:
            name, width, height = self._resolve_photo_args(
                photo_name, max_width_px, max_height_px
            )
            name = _validate_code_string("photo_name", name)
            context = f"place_photo name={name}"
            width, height = self._validate_photo_args(
                name, width, height, skip_http_redirect, context
            )
            call_timeout = self._validate_positive_timeout(timeout, context)
        except ConfigError as exc:
            raise self._with_context(exc, "place_photo")
        except Exception as exc:
            raise self._invalid_arguments("place_photo", exc) from exc
        tagged = await self._run_async_call(
            "place_photo",
            None,
            context,
            lambda: inner.place_photo_with_meta_async(
                name, width, height, skip_http_redirect, call_timeout
            ),
        )
        try:
            status = tagged[3]
        except IndexError:
            # A tuple too short to carry its status is too short
            # for the guarded conversion too. Run it without the
            # status and let the guard translate the malformed
            # shape into the conversion DecodeError (audit A50-226).
            return self._convert(_photo_result, tagged, context)
        return self._convert(_photo_result, tagged, context, status=status)

    async def place_photo_uri(
        self,
        photo_name: str | Photo,
        *,
        max_width_px: Optional[int] = None,
        max_height_px: Optional[int] = None,
        timeout: Optional[float] = None,
    ) -> PhotoUriResult:
        """Async version of ``Client.place_photo_uri``."""
        result = await self.place_photo(
            photo_name,
            max_width_px=max_width_px,
            max_height_px=max_height_px,
            skip_http_redirect=True,
            timeout=timeout,
        )
        if not isinstance(result, PhotoUriResult):
            raise DecodeError(
                f"expected PhotoUriResult from place_photo_uri, got {type(result).__name__}",
                context="place_photo_uri",
            )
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
        """Async version of ``Client.place_photos``."""
        self._ensure_open("place_photos")
        try:
            if isinstance(photos, (str, bytes)):
                rendered, detonation = _guarded_repr(photos)
                _refuse(
                    f"photos must be an iterable of Photo or str, got {rendered}",
                    detonation,
                )
            concurrency = self._validate_int_range(
                "max_concurrency", max_concurrency, 1, 32
            )
            assert concurrency is not None
            call_timeout = self._validate_positive_timeout(timeout, "place_photos")
            photo_list = _materialize_bounded(
                "photos", photos, MAX_MATERIALIZED_ITEMS
            )
            resolved: list[tuple[str, Optional[int], Optional[int]]] = []
            for item in photo_list:
                name, width, height = self._resolve_photo_args(
                    item, max_width_px, max_height_px
                )
                name = _validate_code_string("photo_name", name)
                width, height = self._validate_photo_args(
                    name, width, height, False, "place_photos"
                )
                assert name is not None
                resolved.append((name, width, height))
        except ConfigError as exc:
            raise self._with_context(exc, "place_photos")
        except Exception as exc:
            raise self._invalid_arguments("place_photos", exc) from exc
        if not resolved:
            return []
        sem = asyncio.Semaphore(concurrency)

        async def fetch_one(
            entry: tuple[str, Optional[int], Optional[int]],
        ) -> PhotoMedia:
            name, width, height = entry
            async with sem:
                res = await self.place_photo(
                    name,
                    max_width_px=width,
                    max_height_px=height,
                    skip_http_redirect=False,
                    timeout=call_timeout,
                )
            if not isinstance(res, PhotoMedia):
                raise DecodeError(
                    f"expected PhotoMedia from place_photos, got {type(res).__name__}",
                    context=f"place_photos name={name}",
                )
            return res

        return list(await asyncio.gather(*(fetch_one(item) for item in resolved)))

    async def __aenter__(self) -> "AsyncClient":
        return self

    async def __aexit__(
        self, exc_type: object, exc_value: object, traceback: object
    ) -> None:
        self.close()
