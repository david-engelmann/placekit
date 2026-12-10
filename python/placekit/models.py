"""Typed response models for placekit.

Responses arrive as dataclasses with attribute access, never raw dicts.
Fields this client version does not model yet are preserved verbatim
on ``raw``. Every model object that decodes from a JSON object
preserves that object on its ``raw``, so nothing the API returns is
silently lost at any level of the tree. ``raw`` shares no mutable
state with any other copy. ``PhotoMedia`` is the
one class with no ``raw``, because its payload is bytes rather than
a JSON object.

Responses populate attributes only from fields the response
carried, and the response carries only what the field mask
requested and the API had values for. An optional attribute that
reads None was not returned, and not returned covers both fields
the mask never requested and fields the API had no value for,
which cannot be told apart from the object. List attributes read
an empty list in the same state, and a few string and number
attributes read their empty default. The ``raw`` payload answers
the narrower question of what the response carried. A wire name
is a key in ``raw`` exactly when the response carried that field,
at the model layer and through the client alike. Through the
client the core returns the response body beside the typed
value and ``raw`` is built from the body itself, so an explicit
null, an explicitly empty list, an empty string and a zero value
all keep their keys, and no value the wire did not send is ever
fabricated into it. No attribute raises for being
unreturned, and the
way to populate the full modelled set is a ``place_details``
call, whose default mask requests all of it.

The models are frozen value objects. Attribute assignment on a
parsed result raises instead of silently rewriting it, so a result
can be shared without one holder rebinding another holder's fields.
The freeze is shallow by design. List fields and each ``raw`` dict
remain mutable in place, so a holder can still append to
``place.types`` or edit ``place.raw``; only rebinding is refused.
They stay unhashable where they carry list fields, directly or
inside a nested model. A model whose fields are all hashable hashes
by value, as ``LatLng`` does. Every ``raw`` is a deep copy of the
payload it came from, or at the top of a client call the parsed
body itself, which the client built for that call and holds no
other reference to. Either way the caller's dict, a result's raw
and a child's raw share no mutable state.
"""

from __future__ import annotations

import contextvars
import copy
import functools
import math
import os
import sys
from contextlib import contextmanager
from dataclasses import dataclass, field
from decimal import Decimal
from fractions import Fraction
from pathlib import Path
from typing import Any, Iterator, Optional

from . import _placekit
from ._guarded import _safe_repr, _safe_type_name
from .exceptions import ConfigError, DecodeError, PlacesError


def _safe_message(exc: DecodeError) -> str:
    """The message of a child failure, safe to name in a wrap.

    The element wrap names the child message in its own refusal,
    and a caller built error can carry a message object whose
    formatting raises, which would break the wrap itself and
    escape bare. Where the message reads and formats, its text
    is returned unchanged, so no honest wrap message moves a
    byte. Where reading it raises, the error is named through
    the safe repr. Where formatting it raises, the message is
    named through the safe repr instead.
    """
    try:
        message = exc.message
    except Exception:
        return _safe_repr(exc)
    try:
        return f"{message}"
    except Exception:
        return _safe_repr(message)


def _unreadable(model: str, exc: Exception, key: Optional[str] = None) -> DecodeError:
    """The DecodeError for a payload operation that raised.

    One form for every guarded read in this module. A read that
    names a key uses the key form. A whole payload operation uses
    the payload form. The caught exception is named through the
    safe repr, because its own repr can raise too.

    One rule stands behind every guard in this module. A member
    of the library error family raised by a guarded operation
    passes through untouched, with its class, message and chain
    intact, and only an exception from outside the family is
    converted through here.
    """
    if key is None:
        return DecodeError(
            f"{model} payload could not be read: {_safe_repr(exc)}"
        )
    return DecodeError(
        f"{model} payload key {key!r} could not be read: {_safe_repr(exc)}"
    )


def _read(data: dict[str, Any], key: str, model: str) -> Any:
    """Read one payload key under the read guard (Round 55).

    Exactly one get, the call the decoders always made, with an
    Exception the mapping raises converted to a DecodeError
    naming the model and the key, chained from the original, a
    member of the library error family apart, which passes
    through untouched. BaseException is never caught, here as
    everywhere in this module, so process control flow passes
    through untouched.
    """
    try:
        return data.get(key)
    except PlacesError:
        # The library's own verdict, not a payload failure.
        # Never reclassified by this guard.
        raise
    except Exception as exc:
        raise _unreadable(model, exc, key) from exc


def _read_or(data: dict[str, Any], key: str, default: Any, model: str) -> Any:
    """Read one payload key with a default, under the read guard.

    Exactly one get carrying the default, which the caller still
    evaluates at the call site as an argument, exactly as the
    unguarded call did. A raise converts the same way as _read.
    """
    try:
        return data.get(key, default)
    except PlacesError:
        # The library's own verdict, not a payload failure.
        # Never reclassified by this guard.
        raise
    except Exception as exc:
        raise _unreadable(model, exc, key) from exc


def _require(data: dict[str, Any], key: str, model: str) -> Any:
    """Fetch a required payload key or raise a DecodeError naming it.

    One strictness policy for every decoder (RC-18): a missing
    required key is a DecodeError with the key and model named, never
    a bare KeyError and never a fabricated empty object.
    """
    try:
        present = key in data
    except PlacesError:
        # The library's own verdict, not a payload failure.
        # Never reclassified by this guard.
        raise
    except Exception as exc:
        raise _unreadable(model, exc, key) from exc
    if not present:
        raise DecodeError(f"{model} payload is missing required key {key!r}")
    try:
        return data[key]
    except PlacesError:
        # The library's own verdict, not a payload failure.
        # Never reclassified by this guard.
        raise
    except Exception as exc:
        raise _unreadable(model, exc, key) from exc


def _truthy(value: Any, model: str, key: Optional[str] = None) -> bool:
    """The truthiness of one payload value, under the guard.

    The child slot gates ask whether a decoded child value is
    present by asking its truthiness, and a value whose truthiness
    raises escaped bare at the gate. The value is evaluated
    exactly once, the evaluation the gate always made, with a
    raise converted to the could not be read form, a member of
    the library error family apart, which passes through
    untouched.
    """
    try:
        return bool(value)
    except PlacesError:
        # The library's own verdict, not a payload failure.
        # Never reclassified by this guard.
        raise
    except Exception as exc:
        raise _unreadable(model, exc, key) from exc


def _copy_source(value: Any, model: str) -> Any:
    """Deep copy one payload source under the copy wrap.

    The wrap _validate_and_copy_payload has always carried for
    the payload copy, extended to the raw source copies in
    _prepare (Round 55). A copy whose machinery raises surfaces
    as a DecodeError rather than the bare builtin it raised,
    a RecursionError from a deeply nested raw source included.
    A member of the library error family the machinery itself
    raised passes through untouched.
    """
    try:
        return copy.deepcopy(value)
    except PlacesError:
        raise
    except Exception as exc:
        raise _unreadable(model, exc) from exc


def _as_float(value: Any, model: str, key: str) -> float:
    if isinstance(value, bool):
        raise DecodeError(
            f"{model} payload key {key!r} is not a number: {_safe_repr(value)}"
        )
    if isinstance(value, (str, bytes, bytearray)):
        # A string in a number slot is refused, never converted.
        # float() accepts numeric strings, so a malformed payload
        # or a hand-built fixture carrying "4.5" in a rating slot
        # decoded as if well formed, where the string and boolean
        # decoders beside this one refuse wrong-type values
        # outright (audit round 2, A50-002). The wire never
        # encodes a float as a string, so no honest payload
        # reaches this refusal.
        raise DecodeError(
            f"{model} payload key {key!r} is not a number: {_safe_repr(value)}"
        )
    try:
        result = float(value)
    except Exception as exc:
        # The catch is the whole Exception family, matching the
        # integer decoder beside it. A huge integer in a float
        # position raises OverflowError on conversion, which used
        # to escape the direct layer bare (R20-F13), and a payload
        # object whose own float conversion raises must surface
        # the same way, as a DecodeError, never the bare builtin
        # it raised.
        raise DecodeError(
            f"{model} payload key {key!r} is not a number: {_safe_repr(value)}"
        ) from exc
    if not math.isfinite(result):
        # A payload float must be finite (Round 25, Major 2). An
        # infinite or NaN value in a float position decoded
        # unchecked, and the only finiteness guard was the LatLng
        # construction check, whose ConfigError is a caller misuse
        # type, so a malformed payload escaped the decoder
        # contract as the wrong exception and a direct user's
        # except DecodeError handler missed it. The refusal lives
        # here, where every float slot decodes, so coordinates and
        # ratings and distances alike honour the contract. Direct
        # construction keeps its ConfigError: a LatLng built by
        # hand with a non finite value is caller misuse, not a
        # payload.
        raise DecodeError(
            f"{model} payload key {key!r} is not a finite number: {_safe_repr(value)}"
        )
    return result


def _may_refuse_to_print(value: int) -> bool:
    """Whether rendering this integer could trip the print limit.

    An integer with bit length b has at most floor(b * log10(2)) + 1
    decimal digits, and 30103 / 100000 stands strictly above
    log10(2), so the bound computed here never undercounts. Where
    the bound fits the interpreter limit the render provably
    cannot raise and the caller skips it; near the boundary the
    render itself still decides, so the refusal fires at exactly
    the same digit count as an unconditional render. A limit of 0
    disables the interpreter check, and an interpreter without
    sys.get_int_max_str_digits has no limit to trip; both read as
    no risk, matching the behaviour there today (A50-051).
    """
    get_limit = getattr(sys, "get_int_max_str_digits", None)
    if get_limit is None:
        return False
    limit = get_limit()
    if limit == 0:
        return False
    return (value.bit_length() * 30103) // 100000 + 1 > limit


def _as_int(value: Any, model: str, key: str) -> int:
    if isinstance(value, bool):
        raise DecodeError(
            f"{model} payload key {key!r} is not an integer: {_safe_repr(value)}"
        )
    if isinstance(value, (str, bytes, bytearray)):
        # A string in an integer slot is refused, never
        # converted, on the same terms as the float decoder
        # above (audit round 2, A50-002). int() accepts numeric
        # strings, including underscored and whitespace padded
        # forms, so a count sent as "42" decoded silently where
        # the neighbouring decoders refuse wrong types. The one
        # slot whose wire form is a string by design, the money
        # units, decodes through _as_wire_int instead.
        raise DecodeError(
            f"{model} payload key {key!r} is not an integer: {_safe_repr(value)}"
        )
    try:
        fractional = (
            (isinstance(value, float) and not value.is_integer())
            or (
                isinstance(value, Decimal)
                and value != value.to_integral_value()
            )
            or (isinstance(value, Fraction) and value.denominator != 1)
        )
    except Exception as exc:
        raise DecodeError(
            f"{model} payload key {key!r} is not an integer: {_safe_repr(value)}"
        ) from exc
    if fractional:
        # A fractional value in an integer position is refused, not
        # truncated (R20-F03). Silently dropping the fraction made
        # the typed view contradict raw with no signal; the Rust
        # core rejects the same shape at every position it models,
        # and an exactly integral value still decodes normally.
        # The check covers every standard numeric type that can
        # carry a fraction, float and Decimal and Fraction alike,
        # because a recorded payload replayed through a parser
        # that yields Decimal values reaches the same defect with
        # a different type.
        raise DecodeError(
            f"{model} payload key {key!r} is not an integer: {_safe_repr(value)}"
        )
    try:
        result = int(value)
    except Exception as exc:
        raise DecodeError(
            f"{model} payload key {key!r} is not an integer: {_safe_repr(value)}"
        ) from exc
    if _may_refuse_to_print(result):
        try:
            str(result)
        except ValueError as exc:
            # An integer past the interpreter string conversion
            # limit would store successfully and then raise a bare
            # ValueError the first time the result is printed or
            # logged (R20-F14 residue). The client path refuses the
            # same value at the bindings, so the direct layer
            # refuses it here instead. The screen above only
            # decides whether this render is needed at all; the
            # refusal itself is the render's, unchanged (A50-051).
            raise DecodeError(
                f"{model} payload key {key!r} is an integer too large "
                f"to print: {exc}"
            ) from exc
    return result


def _as_wire_int(value: Any, model: str, key: str) -> int:
    """Decode the one integer slot the wire carries as a string.

    The money units are an int64, and the wire encoding of an
    int64 is a JSON string, so this decoder accepts the string
    form where _as_int refuses strings everywhere else (audit
    round 2, A50-002). The accepted string is an optional minus
    sign and ASCII digits, inside the int64 range the core
    enforces on the client path. A value
    that already arrived as a number decodes through _as_int on
    the usual terms, which is the shape the client path hands
    this layer.
    """
    if isinstance(value, str):
        digits = value[1:] if value.startswith("-") else value
        # The length bound is the int64 bound in digit form, and
        # it also keeps the conversion below the interpreter's
        # digit limit, whose refusal would escape as a bare
        # ValueError instead of this decoder's DecodeError.
        if (
            digits
            and len(digits) <= 19
            and all("0" <= char <= "9" for char in digits)
        ):
            result = int(value)
            if -(2**63) <= result <= 2**63 - 1:
                return result
        raise DecodeError(
            f"{model} payload key {key!r} is not an integer: {_safe_repr(value)}"
        )
    return _as_int(value, model, key)


def _as_str(value: Any, model: str, key: str) -> Optional[str]:
    """Decode one declared string slot.

    A value that is not a string and not null is refused with a
    DecodeError instead of being stored verbatim in a slot whose
    type declaration forbids it (R20-F04). Null passes through
    exactly as it always has. The Round 16 typed position null
    settlements govern null at these positions and are not
    reopened; this check governs the wrong type family only, so a
    number, a boolean, a list or an object in a string slot is the
    defect refused here, never a null.
    """
    if value is None or isinstance(value, str):
        return value
    raise DecodeError(
        f"{model} payload key {key!r} is not a string: {_safe_repr(value)}"
    )


def _optional_int(value: Any, model: str, key: str) -> Optional[int]:
    return None if value is None else _as_int(value, model, key)


def _optional_bool(value: Any, model: str, key: str) -> Optional[bool]:
    if value is None:
        return None
    if isinstance(value, bool):
        return value
    raise DecodeError(
        f"{model} payload key {key!r} is not a boolean: {_safe_repr(value)}"
    )


def _str_list(value: Any, model: str, key: str) -> list[str]:
    """Decode a list of strings; a bare string is a DecodeError, never
    shredded into one-character items.

    The value must be a JSON array shape. A mapping in the slot is
    refused rather than read as its keys, which fabricated list
    contents the payload never sent as a list (R20-F12), and an
    element that is not a string is refused instead of being stored
    unchecked. A null element still lands as None at its wire
    index, under the Round 16 typed position null settlement for
    modelled string lists, which this check does not reopen.
    """
    if isinstance(value, (str, bytes)):
        raise DecodeError(
            f"{model} payload key {key!r} is a single string, not a list"
        )
    if not isinstance(value, (list, tuple)):
        raise DecodeError(
            f"{model} payload key {key!r} is not a list: {_safe_repr(value)}"
        )
    try:
        items = list(value)
    except PlacesError:
        # The library's own verdict, not a payload failure.
        # Never reclassified by this guard.
        raise
    except Exception as exc:
        # A list subclass whose own iteration raises must surface
        # as a DecodeError, not the bare builtin it raised. The
        # helper trusts the container protocol, so the read is
        # guarded the way the payload preparation is.
        raise DecodeError(
            f"{model} payload key {key!r} could not be read "
            f"as a list: {_safe_repr(exc)}"
        ) from exc
    for item in items:
        if item is not None and not isinstance(item, str):
            raise DecodeError(
                f"{model} payload key {key!r} holds an item that "
                f"is not a string: {_safe_repr(item)}"
            )
    return items


def _model_list(value: Any, model: str, key: str) -> list:
    """Validate one payload slot that must carry a JSON array of
    sub payloads, so a scalar, a mapping or a null in the slot is a
    DecodeError naming the slot instead of a bare builtin from the
    iteration that follows (R20-F05)."""
    if isinstance(value, (list, tuple)):
        try:
            return list(value)
        except PlacesError:
            # The library's own verdict, not a payload failure.
            # Never reclassified by this guard.
            raise
        except Exception as exc:
            raise DecodeError(
                f"{model} payload key {key!r} could not be read "
                f"as a list: {_safe_repr(exc)}"
            ) from exc
    raise DecodeError(
        f"{model} payload key {key!r} is not a list: {_safe_repr(value)}"
    )


def _model_elements(
    value: Any, model: str, key: str, raw: Any, decode: Any
) -> list:
    """Decode one list of sub payloads, naming the position of a
    failure.

    Every list of child models decodes through here, so when one
    element fails, the refusal names the parent model, the wire
    key and the element index in front of the child's own
    message, instead of the child's message alone losing which
    element of the collection failed (Round 24, the actionable
    half of the decode dialect finding). ``decode`` is the child
    class's ``from_api``, called with the element and its raw
    source at the same index. A failure in the library's own
    error family other than DecodeError, a ConfigError from a
    construction guard above all, is not reclassified here. It
    passes through with its class, message and chain untouched.
    The child message the DecodeError arm names is rendered
    through the safe message helper, so a caller built error
    whose message object breaks formatting cannot break the
    wrap itself.
    """
    decoded = []
    for i, item in enumerate(_model_list(value, model, key)):
        # The raw read sits outside the try: its own DecodeError
        # reports the raw source could not be read, and the arm
        # below frames only the element decoder's failures (audit
        # A50-176).
        raw_item = _raw_element(raw, key, i, item, model)
        try:
            decoded.append(decode(item, raw_item))
        except DecodeError as exc:
            raise DecodeError(
                f"{model} payload key {key!r} element {i} failed "
                f"to decode: {_safe_message(exc)}"
            ) from exc
        except PlacesError:
            # The library's own verdict, not a payload read
            # failure. Never reclassified by this catch.
            raise
        except Exception as exc:
            raise DecodeError(
                f"{model} payload key {key!r} element {i} could not "
                f"be read: {_safe_repr(exc)}"
            ) from exc
    return decoded


#: The deepest container nesting a ``from_api`` payload may carry.
#: Past it the payload is refused with a DecodeError before any
#: decoding runs, so deep nesting can no longer kill decoding with
#: a bare RecursionError inside the payload copy (R20-F06). The
#: wire path stops earlier, at the Rust parser limit; this guard
#: is the direct layer's own stated bound, in the same spirit as
#: the client body guard of the same depth.
_MAX_PAYLOAD_DEPTH = 128

# The kind tags of one payload walk trace event, in the shape the
# core depth verdict reads (Round 55). A mapping visit carries
# tag 0 and a list or tuple visit carries tag 1. Each event is
# packed into one integer for the crossing, the depth shifted
# left one bit and the tag in the lowest bit, so the trace the
# core reads is a list of integers and the verdict over the
# packed form is the verdict over the pairs it replaces.
_TRACE_KIND_MAPPING = 0
_TRACE_KIND_SEQUENCE = 1


_decode_depth: contextvars.ContextVar[int] = contextvars.ContextVar(
    "placekit_decode_depth", default=0
)

_decode_plain: contextvars.ContextVar[bool] = contextvars.ContextVar(
    "placekit_decode_plain", default=False
)


def _rooted_decode(fn: Any) -> Any:
    """Bracket one ``from_api`` decode as a validation root.

    Every model decoder carries this under its ``classmethod``.
    The outermost decode in a call stack runs at depth one and
    its payload walk covers the whole tree. The decoders it
    calls into for child models run nested, and a nested
    decoder skips its own walk only when the enclosing walk
    found the whole tree plain, meaning every container in it
    is an exact dict, list or tuple whose container protocols
    cannot run caller code (audit A50-044). A tree carrying
    any container subclass keeps the full walk at every level,
    so the caller object operation sequence of a hostile
    payload is exactly what it was before the skip existed.
    A decoder called directly by user code is the outermost
    call and validates in full. A decode that raises still
    resets the state, so a later call starts at the root
    again.
    """

    @functools.wraps(fn)
    def wrapper(*args: Any, **kwargs: Any) -> Any:
        token = _decode_depth.set(_decode_depth.get() + 1)
        plain_token = None
        if _decode_depth.get() == 1:
            plain_token = _decode_plain.set(False)
        try:
            return fn(*args, **kwargs)
        finally:
            _decode_depth.reset(token)
            if plain_token is not None:
                _decode_plain.reset(plain_token)

    return wrapper


def _validate_payload(data: Any, model: str) -> None:
    """Validate one ``from_api`` payload without copying it.

    The payload must be a JSON object and its container nesting
    must stay within the stated depth guard, so deep nesting can
    no longer kill decoding with a bare RecursionError inside the
    payload copy (R20-F06). The walk trusts the payload's own
    container protocols, so a mapping whose values method raises
    surfaces as a DecodeError rather than the bare builtin it
    raised, a member of the library error family apart, which
    passes through untouched. BaseException subclasses are
    process control flow and pass through untouched, here as
    everywhere in the library.

    The walk itself stays here, reading the payload through its
    own container protocols in the order it always has. The depth
    verdict is decided in the Rust core over a trace of the walk,
    one event per container visit carrying its kind and its
    depth packed into a single integer, and the trace stops at
    the first visit past the
    limit, so no container past that visit is read (Round 55).

    Inside one rooted decode (see ``_rooted_decode``) a nested
    call runs only the object check above when the enclosing
    walk found the whole tree plain. A plain tree's containers
    are exact dicts, lists and tuples, so their container
    protocols cannot run caller code and a repeated walk could
    only repeat the root's verdict over ground the root already
    covered, because decoders read subtrees of the one payload
    and never mutate them (audit A50-044). A tree carrying any
    container subclass is walked at every level exactly as
    before, so a hostile container still meets the walk, and
    converts through it, at every decoder seat. A decoder
    called directly is its own root and validates its input
    in full.
    """
    if not isinstance(data, dict):
        name = _safe_type_name(data)
        if name is None:
            name = "<unrepresentable value>"
        raise DecodeError(
            f"{model} payload must be an object, got "
            f"{name}: {_safe_repr(data)}"
        )
    if _decode_depth.get() > 1 and _decode_plain.get():
        return
    trace: list[int] = []
    plain = True
    try:
        stack = [(data, 1)]
        while stack:
            node, depth = stack.pop()
            if isinstance(node, dict):
                if type(node) is not dict:
                    plain = False
                trace.append((depth << 1) | _TRACE_KIND_MAPPING)
                if depth > _MAX_PAYLOAD_DEPTH:
                    break
                for child in node.values():
                    stack.append((child, depth + 1))
            elif isinstance(node, (list, tuple)):
                if type(node) is not list and type(node) is not tuple:
                    plain = False
                trace.append((depth << 1) | _TRACE_KIND_SEQUENCE)
                if depth > _MAX_PAYLOAD_DEPTH:
                    break
                for child in node:
                    stack.append((child, depth + 1))
    except PlacesError:
        raise
    except Exception as exc:
        raise DecodeError(
            f"{model} payload could not be read: {_safe_repr(exc)}"
        ) from exc
    if _decode_depth.get() == 1:
        # Only the root walk publishes the plainness verdict.
        # A nested walk that runs because the flag is still
        # false must not publish its own subtree's verdict,
        # or a plain sibling decoded first would set the flag
        # and disarm the walk for a hostile sibling decoded
        # after it (audit A50-121).
        _decode_plain.set(plain)
    if not _placekit.models_payload_depth_within_limit(trace):
        raise DecodeError(
            f"{model} payload is nested deeper than "
            f"{_MAX_PAYLOAD_DEPTH} levels"
        )


def _validate_and_copy_payload(data: Any, model: str) -> dict[str, Any]:
    """Validate and copy one ``from_api`` payload.

    Every decoder in this module promises one strictness policy
    (RC-18): a malformed payload raises a DecodeError naming the
    problem, never a bare builtin. That promise starts here. The
    payload is validated under ``_validate_payload`` and only then
    is it deep copied for decoding (R20-F05 and F06).
    """
    _validate_payload(data, model)
    return _copy_source(data, model)


class _DecodeOwnership:
    """The ownership state of one client conversion.

    The state pairs the parsed body tree the client built for one
    conversion with the process that opened the window. The
    pairing with the process id mirrors the bindings runtime slot
    across fork (Round 19). A child process forked mid conversion
    inherits the memory but not the conversion, so it must not
    inherit the window either.
    """

    __slots__ = ("pid", "raw_root")

    def __init__(self, raw_root: dict[str, Any]) -> None:
        self.pid = os.getpid()
        self.raw_root = raw_root


_decode_ownership: contextvars.ContextVar[Optional[_DecodeOwnership]] = (
    contextvars.ContextVar("placekit_decode_ownership", default=None)
)


@contextmanager
def _owned_decode(raw_root: dict[str, Any]) -> Iterator[None]:
    """Mark the conversion the client runs over one parsed body.

    Inside the window the model layer knows both decode sources
    are owned by the call itself. The client built the typed dict
    fresh in the bindings for this call and parsed the body text
    for this conversion alone, and it drops both when the call
    returns. That ownership is what makes the copies the direct
    layer needs against caller supplied input redundant here,
    under the decoder discipline this module holds. Decoders read
    their payload, they never mutate it, and they never retain a
    part of it outside ``raw``. Only the client opens the window,
    and only around the conversion of one response.
    """
    token = _decode_ownership.set(_DecodeOwnership(raw_root))
    try:
        yield
    finally:
        _decode_ownership.reset(token)


def _ownership() -> Optional[_DecodeOwnership]:
    ownership = _decode_ownership.get()
    if ownership is None:
        return None
    if ownership.pid == os.getpid():
        return ownership
    # The state was inherited across a fork: this process is not
    # the process that opened the window, so the window is not
    # its to use. The refusal now also clears the state (Round
    # 29). The state holds the parent process's parsed body tree,
    # and leaving it in the variable would keep that tree
    # reachable in the child for the child's whole life even
    # though no decode here can ever adopt it. The clear is a
    # plain set rather than a token reset, because this process
    # holds no token for the inherited state. A token reset
    # arriving later from an inherited window frame can restore
    # the stale state, and the process check above then refuses
    # and clears it again on the next read, so no path adopts it
    # either way.
    _decode_ownership.set(None)
    return None


def _prepare(
    data: Any, raw: Optional[dict[str, Any]], model: str
) -> tuple[dict[str, Any], Any]:
    """Settle the two sources of one ``from_api`` decode.

    Every decoder opens with this call. It validates the payload
    under the same rules as ``_validate_and_copy_payload`` and returns the
    payload to read attributes from beside the payload to keep as
    the node's ``raw``, with the copies between them paid only
    where a copy is load bearing (Round 21).

    Off the client path the payload is deep copied once, because
    a direct caller keeps their dict and the result must share no
    mutable state with it. When the caller hands the same object
    as both sources, which is what every child decode on that
    path receives, the one copy serves both and no second copy is
    made. A raw source handed over separately is deep copied,
    because a node's raw must share no mutable state with its
    parent's raw or with the caller's.

    Inside a client conversion both sources are already owned by
    the call, so the payload is read in place and only raw is
    copied, once per node below the first. The first node's raw
    is the parsed body itself, adopted rather than copied,
    because the client built that tree for this conversion and
    nothing outside the result ever holds it.
    """
    ownership = _ownership()
    if ownership is not None:
        _validate_payload(data, model)
        if raw is ownership.raw_root:
            return data, raw
        if raw is None or raw is data:
            # A node whose raw source is its own payload, because
            # the raw tree held no subtree for it, still keeps a
            # raw of its own, copied from the payload it reads.
            return data, _copy_source(data, model)
        return data, _copy_source(raw, model)
    prepared = _validate_and_copy_payload(data, model)
    if raw is None or raw is data:
        return prepared, prepared
    return prepared, _copy_source(raw, model)


def _raw_subtree(raw: Any, key: str, fallback: Any, model: str) -> Any:
    """The raw source for a child model under one wire key.

    When the raw source carries the key, its subtree is the child's
    raw source, an explicit null included. When a raw source is
    supplied and it does not carry the key, the child raw is empty.
    The attribute source subtree is never substituted on a supplied
    raw source, because the typed tree carries defaulted children
    the wire never sent (the viewport corners above all), and the
    substitution would fabricate a raw for a child the body never
    mentioned. Each decoder names the wire key it reads, which is
    the same key the raw source is read under, so the two trees
    stay aligned by construction. With no raw source supplied the
    decoder default makes the raw source the attribute source
    itself, so any key a child is decoded from is present by
    construction and the direct model layer behaviour is unchanged.
    A raw source that is not an object at all keeps the attribute
    source, which is the explicit null and malformed subtree case
    the decoders have always read that way.
    """
    if isinstance(raw, dict):
        return _read_or(raw, key, {}, model)
    return fallback


def _raw_element(raw: Any, key: str, index: int, fallback: Any, model: str) -> Any:
    """The raw source for one element of a list child, by wire
    index, with the attribute element as the fallback when the raw
    source has no element at that index. The length test and the
    index read sit under the same guard as the raw get above
    them, because a container that passes the isinstance test can
    still be a list subclass whose length or index operation
    raises."""
    if isinstance(raw, dict):
        items = _read(raw, key, model)
        if isinstance(items, list):
            try:
                if index < len(items):
                    return items[index]
            except PlacesError:
                # The library's own verdict, not a payload failure.
                # Never reclassified by this guard.
                raise
            except Exception as exc:
                raise _unreadable(model, exc, key) from exc
    return fallback


def _reject_bare_string(model: str, field_name: str, value: Any) -> None:
    """Direct construction guard (RT5-L3): a list-typed field handed
    a bare string or bytes value would otherwise store it unchecked,
    and iterating the field later would yield one-character items,
    the shred the decoders already refuse on the response side."""
    if isinstance(value, (str, bytes)):
        raise ConfigError(
            f"{model} field {field_name!r} must be a list, not a "
            f"single string: {_safe_repr(value)}"
        )


def _place_id_from_name(name_value: Optional[str]) -> str:
    """The Place id derived from the decoded resource name.

    The derivation strips the places prefix through the unbound
    str method, so a string subclass override can neither raise
    there nor steer the stored id (Round 55). A value that is
    not a string derives nothing. A value that only claims to
    be a string, through a class attribute answer the isinstance
    test believes, makes the descriptor itself refuse, and that
    refusal converts through the read wrap naming the name key,
    so the derivation never escapes bare on a spoofed name. The
    unbound call runs no caller code on a genuine string, so no
    member of the library error family can arise inside it.
    """
    if not isinstance(name_value, str):
        return ""
    try:
        return str.removeprefix(name_value, "places/")
    except Exception as exc:
        raise _unreadable("Place", exc, "name") from exc


@dataclass(frozen=True, slots=True)
class LocalizedText:
    """A text value paired with its language."""

    text: str
    language_code: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "LocalizedText":
        data, raw = _prepare(data, raw, "LocalizedText")
        return cls(
            text=_as_str(
                _read_or(data, "text", "", "LocalizedText"),
                "LocalizedText",
                "text",
            ),
            language_code=_as_str(
                _read(data, "languageCode", "LocalizedText"),
                "LocalizedText",
                "languageCode",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class LatLng:
    """A latitude/longitude pair.

    Construction validates the values are finite numbers of
    type int or float (bools and strings are not coordinates,
    and the wider numeric types the decoders accept are not
    accepted here). Range is a request-side
    rule enforced by the client at call time, so a LatLng decoded
    from a response is preserved exactly as the API sent it.
    """

    latitude: float
    longitude: float
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        for name, value in (
            ("latitude", self.latitude),
            ("longitude", self.longitude),
        ):
            try:
                finite = (
                    not isinstance(value, bool)
                    and isinstance(value, (int, float))
                    and math.isfinite(float(value))
                )
            except Exception:
                finite = False
            if not finite:
                raise ConfigError(
                    f"LatLng {name} must be a finite int or float, "
                    f"got {_safe_repr(value)}"
                )

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "LatLng":
        data, raw = _prepare(data, raw, "LatLng")
        return cls(
            latitude=_as_float(_require(data, "latitude", "LatLng"), "LatLng", "latitude"),
            longitude=_as_float(
                _require(data, "longitude", "LatLng"), "LatLng", "longitude"
            ),
            raw=raw,
        )

    def to_api(self) -> dict[str, float]:
        return {"latitude": float(self.latitude), "longitude": float(self.longitude)}


@dataclass(frozen=True, slots=True)
class AuthorAttribution:
    """Credit for a photo author."""

    display_name: str = ""
    uri: str = ""
    photo_uri: str = ""
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "AuthorAttribution":
        data, raw = _prepare(data, raw, "AuthorAttribution")
        return cls(
            display_name=_as_str(
                _read_or(data, "displayName", "", "AuthorAttribution"),
                "AuthorAttribution",
                "displayName",
            ),
            uri=_as_str(
                _read_or(data, "uri", "", "AuthorAttribution"),
                "AuthorAttribution",
                "uri",
            ),
            photo_uri=_as_str(
                _read_or(data, "photoUri", "", "AuthorAttribution"),
                "AuthorAttribution",
                "photoUri",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Attribution:
    """Provider attribution attached to a place."""

    provider: str = ""
    provider_uri: str = ""
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Attribution":
        data, raw = _prepare(data, raw, "Attribution")
        return cls(
            provider=_as_str(
                _read_or(data, "provider", "", "Attribution"),
                "Attribution",
                "provider",
            ),
            provider_uri=_as_str(
                _read_or(data, "providerUri", "", "Attribution"),
                "Attribution",
                "providerUri",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Photo:
    """A photo attached to a place.

    Pass the ``Photo`` itself to ``Client.place_photo`` or
    ``AsyncClient.place_photo`` to download the image, or pass its
    ``name`` as a string. Passing the Photo with no size arguments
    downloads at the photo native width up to the API cap of 4800,
    or at the photo height when it carries no width.
    """

    name: str
    width_px: int = 0
    height_px: int = 0
    author_attributions: list[AuthorAttribution] = field(default_factory=list)
    #: Link where users can flag a problem with this photo.
    flag_content_uri: Optional[str] = None
    #: Link to view this photo on Google Maps.
    google_maps_uri: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("Photo", "author_attributions", self.author_attributions)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Photo":
        data, raw = _prepare(data, raw, "Photo")
        return cls(
            name=_as_str(_read_or(data, "name", "", "Photo"), "Photo", "name"),
            width_px=_as_int(_read_or(data, "widthPx", 0, "Photo"), "Photo", "widthPx"),
            height_px=_as_int(
                _read_or(data, "heightPx", 0, "Photo"),
                "Photo",
                "heightPx",
            ),
            author_attributions=_model_elements(
                _read_or(data, "authorAttributions", [], "Photo"),
                "Photo",
                "authorAttributions",
                raw,
                AuthorAttribution.from_api,
            ),
            flag_content_uri=_as_str(
                _read(data, "flagContentUri", "Photo"), "Photo", "flagContentUri"
            ),
            google_maps_uri=_as_str(
                _read(data, "googleMapsUri", "Photo"), "Photo", "googleMapsUri"
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Date:
    """A calendar date. A zero component means it was unset."""

    year: int = 0
    month: int = 0
    day: int = 0
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Date":
        data, raw = _prepare(data, raw, "Date")
        return cls(
            year=_as_int(_read_or(data, "year", 0, "Date"), "Date", "year"),
            month=_as_int(_read_or(data, "month", 0, "Date"), "Date", "month"),
            day=_as_int(_read_or(data, "day", 0, "Date"), "Date", "day"),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class OpeningPoint:
    """One end of an opening period.

    ``day`` is 0 for Sunday through 6 for Saturday. The first period in a
    list does not start on any fixed day, and period order is independent
    of the weekday description order.
    """

    date: Optional[Date] = None
    truncated: Optional[bool] = None
    day: Optional[int] = None
    hour: Optional[int] = None
    minute: Optional[int] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "OpeningPoint":
        data, raw = _prepare(data, raw, "OpeningPoint")
        date = _read(data, "date", "OpeningPoint")
        return cls(
            date=Date.from_api(date, _raw_subtree(raw, "date", date, "OpeningPoint"))
            if _truthy(date, "OpeningPoint", "date")
            else None,
            truncated=_optional_bool(
                _read(data, "truncated", "OpeningPoint"),
                "OpeningPoint",
                "truncated",
            ),
            day=_optional_int(
                _read(data, "day", "OpeningPoint"),
                "OpeningPoint",
                "day",
            ),
            hour=_optional_int(
                _read(data, "hour", "OpeningPoint"),
                "OpeningPoint",
                "hour",
            ),
            minute=_optional_int(
                _read(data, "minute", "OpeningPoint"),
                "OpeningPoint",
                "minute",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Period:
    """A single open/close span within opening hours."""

    open: Optional[OpeningPoint] = None
    close: Optional[OpeningPoint] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Period":
        data, raw = _prepare(data, raw, "Period")
        open_point = _read(data, "open", "Period")
        close_point = _read(data, "close", "Period")
        return cls(
            open=OpeningPoint.from_api(
                open_point, _raw_subtree(raw, "open", open_point, "Period")
            )
            if _truthy(open_point, "Period", "open")
            else None,
            close=OpeningPoint.from_api(
                close_point, _raw_subtree(raw, "close", close_point, "Period")
            )
            if _truthy(close_point, "Period", "close")
            else None,
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class SpecialDay:
    """A day on which the hours differ from the regular schedule,
    carried inside current opening hours."""

    date: Optional[Date] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "SpecialDay":
        data, raw = _prepare(data, raw, "SpecialDay")
        date = _read(data, "date", "SpecialDay")
        return cls(
            date=Date.from_api(date, _raw_subtree(raw, "date", date, "SpecialDay"))
            if _truthy(date, "SpecialDay", "date")
            else None,
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class OpeningHours:
    """Regular opening hours of a place."""

    open_now: Optional[bool] = None
    periods: list[Period] = field(default_factory=list)
    weekday_descriptions: list[str] = field(default_factory=list)
    #: When the place next closes, as an unparsed timestamp string.
    #: Present on an open place. Absent (None) when the API sends none.
    next_close_time: Optional[str] = None
    #: When the place next opens, as an unparsed timestamp string.
    next_open_time: Optional[str] = None
    special_days: list[SpecialDay] = field(default_factory=list)
    #: Which kind of secondary hours this entry describes (for example
    #: drive through or delivery hours). Set on the secondary opening
    #: hours lists of a place, absent on regular and current hours.
    secondary_hours_type: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("OpeningHours", "periods", self.periods)
        _reject_bare_string(
            "OpeningHours", "weekday_descriptions", self.weekday_descriptions
        )
        _reject_bare_string("OpeningHours", "special_days", self.special_days)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "OpeningHours":
        data, raw = _prepare(data, raw, "OpeningHours")
        return cls(
            open_now=_optional_bool(
                _read(data, "openNow", "OpeningHours"),
                "OpeningHours",
                "openNow",
            ),
            periods=_model_elements(
                _read_or(data, "periods", [], "OpeningHours"),
                "OpeningHours",
                "periods",
                raw,
                Period.from_api,
            ),
            weekday_descriptions=_str_list(
                _read_or(data, "weekdayDescriptions", [], "OpeningHours"),
                "OpeningHours",
                "weekdayDescriptions",
            ),
            next_close_time=_as_str(
                _read(data, "nextCloseTime", "OpeningHours"),
                "OpeningHours",
                "nextCloseTime",
            ),
            next_open_time=_as_str(
                _read(data, "nextOpenTime", "OpeningHours"),
                "OpeningHours",
                "nextOpenTime",
            ),
            special_days=_model_elements(
                _read_or(data, "specialDays", [], "OpeningHours"),
                "OpeningHours",
                "specialDays",
                raw,
                SpecialDay.from_api,
            ),
            secondary_hours_type=_as_str(
                _read(data, "secondaryHoursType", "OpeningHours"),
                "OpeningHours",
                "secondaryHoursType",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class AddressComponent:
    """One component of a structured address."""

    long_text: str = ""
    short_text: str = ""
    types: list[str] = field(default_factory=list)
    language_code: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("AddressComponent", "types", self.types)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "AddressComponent":
        data, raw = _prepare(data, raw, "AddressComponent")
        return cls(
            long_text=_as_str(
                _read_or(data, "longText", "", "AddressComponent"),
                "AddressComponent",
                "longText",
            ),
            short_text=_as_str(
                _read_or(data, "shortText", "", "AddressComponent"),
                "AddressComponent",
                "shortText",
            ),
            types=_str_list(
                _read_or(data, "types", [], "AddressComponent"),
                "AddressComponent",
                "types",
            ),
            language_code=_as_str(
                _read(data, "languageCode", "AddressComponent"),
                "AddressComponent",
                "languageCode",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class PlusCode:
    """Plus code location reference for a place."""

    global_code: str = ""
    compound_code: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "PlusCode":
        data, raw = _prepare(data, raw, "PlusCode")
        return cls(
            global_code=_as_str(
                _read_or(data, "globalCode", "", "PlusCode"),
                "PlusCode",
                "globalCode",
            ),
            compound_code=_as_str(
                _read(data, "compoundCode", "PlusCode"), "PlusCode", "compoundCode"
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Viewport:
    """A rectangular area bounded by its low and high corners."""

    low: LatLng
    high: LatLng
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Viewport":
        data, raw = _prepare(data, raw, "Viewport")
        low = _require(data, "low", "Viewport")
        high = _require(data, "high", "Viewport")
        return cls(
            low=LatLng.from_api(low, _raw_subtree(raw, "low", low, "Viewport")),
            high=LatLng.from_api(high, _raw_subtree(raw, "high", high, "Viewport")),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class PostalAddress:
    """A postal address in structured form."""

    region_code: Optional[str] = None
    language_code: Optional[str] = None
    postal_code: Optional[str] = None
    administrative_area: Optional[str] = None
    locality: Optional[str] = None
    address_lines: list[str] = field(default_factory=list)
    sublocality: Optional[str] = None
    organization: Optional[str] = None
    recipients: list[str] = field(default_factory=list)
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("PostalAddress", "address_lines", self.address_lines)
        _reject_bare_string("PostalAddress", "recipients", self.recipients)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "PostalAddress":
        data, raw = _prepare(data, raw, "PostalAddress")
        return cls(
            region_code=_as_str(
                _read(data, "regionCode", "PostalAddress"),
                "PostalAddress",
                "regionCode",
            ),
            language_code=_as_str(
                _read(data, "languageCode", "PostalAddress"),
                "PostalAddress",
                "languageCode",
            ),
            postal_code=_as_str(
                _read(data, "postalCode", "PostalAddress"),
                "PostalAddress",
                "postalCode",
            ),
            administrative_area=_as_str(
                _read(data, "administrativeArea", "PostalAddress"),
                "PostalAddress",
                "administrativeArea",
            ),
            locality=_as_str(
                _read(data, "locality", "PostalAddress"),
                "PostalAddress",
                "locality",
            ),
            address_lines=_str_list(
                _read_or(data, "addressLines", [], "PostalAddress"),
                "PostalAddress",
                "addressLines",
            ),
            sublocality=_as_str(
                _read(data, "sublocality", "PostalAddress"),
                "PostalAddress",
                "sublocality",
            ),
            organization=_as_str(
                _read(data, "organization", "PostalAddress"),
                "PostalAddress",
                "organization",
            ),
            recipients=_str_list(
                _read_or(data, "recipients", [], "PostalAddress"),
                "PostalAddress",
                "recipients",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Review:
    """One user review of a place, as carried on Place Details results."""

    name: str = ""
    relative_publish_time_description: str = ""
    text: Optional[LocalizedText] = None
    original_text: Optional[LocalizedText] = None
    rating: Optional[float] = None
    author_attribution: Optional[AuthorAttribution] = None
    #: When the review was published, as an unparsed timestamp string.
    publish_time: Optional[str] = None
    flag_content_uri: Optional[str] = None
    google_maps_uri: Optional[str] = None
    visit_date: Optional[Date] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Review":
        data, raw = _prepare(data, raw, "Review")
        text = _read(data, "text", "Review")
        original = _read(data, "originalText", "Review")
        rating = _read(data, "rating", "Review")
        attribution = _read(data, "authorAttribution", "Review")
        visit = _read(data, "visitDate", "Review")
        return cls(
            name=_as_str(_read_or(data, "name", "", "Review"), "Review", "name"),
            relative_publish_time_description=_as_str(
                _read_or(data, "relativePublishTimeDescription", "", "Review"),
                "Review",
                "relativePublishTimeDescription",
            ),
            text=LocalizedText.from_api(text, _raw_subtree(raw, "text", text, "Review"))
            if _truthy(text, "Review", "text")
            else None,
            original_text=LocalizedText.from_api(
                original, _raw_subtree(raw, "originalText", original, "Review")
            )
            if _truthy(original, "Review", "originalText")
            else None,
            rating=(
                _as_float(rating, "Review", "rating")
                if rating is not None
                else None
            ),
            author_attribution=(
                AuthorAttribution.from_api(
                    attribution,
                    _raw_subtree(raw, "authorAttribution", attribution, "Review"),
                )
                if _truthy(attribution, "Review", "authorAttribution")
                else None
            ),
            publish_time=_as_str(
                _read(data, "publishTime", "Review"), "Review", "publishTime"
            ),
            flag_content_uri=_as_str(
                _read(data, "flagContentUri", "Review"), "Review", "flagContentUri"
            ),
            google_maps_uri=_as_str(
                _read(data, "googleMapsUri", "Review"), "Review", "googleMapsUri"
            ),
            visit_date=Date.from_api(
                visit,
                _raw_subtree(raw, "visitDate", visit, "Review"),
            )
            if _truthy(visit, "Review", "visitDate")
            else None,
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class PaymentOptions:
    """Payment methods a place accepts."""

    accepts_credit_cards: Optional[bool] = None
    accepts_debit_cards: Optional[bool] = None
    accepts_cash_only: Optional[bool] = None
    accepts_nfc: Optional[bool] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "PaymentOptions":
        data, raw = _prepare(data, raw, "PaymentOptions")
        return cls(
            accepts_credit_cards=_optional_bool(
                _read(data, "acceptsCreditCards", "PaymentOptions"),
                "PaymentOptions",
                "acceptsCreditCards",
            ),
            accepts_debit_cards=_optional_bool(
                _read(data, "acceptsDebitCards", "PaymentOptions"),
                "PaymentOptions",
                "acceptsDebitCards",
            ),
            accepts_cash_only=_optional_bool(
                _read(data, "acceptsCashOnly", "PaymentOptions"),
                "PaymentOptions",
                "acceptsCashOnly",
            ),
            accepts_nfc=_optional_bool(
                _read(data, "acceptsNfc", "PaymentOptions"),
                "PaymentOptions",
                "acceptsNfc",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class ParkingOptions:
    """Parking options a place offers."""

    free_parking_lot: Optional[bool] = None
    paid_parking_lot: Optional[bool] = None
    free_street_parking: Optional[bool] = None
    paid_street_parking: Optional[bool] = None
    valet_parking: Optional[bool] = None
    free_garage_parking: Optional[bool] = None
    paid_garage_parking: Optional[bool] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "ParkingOptions":
        data, raw = _prepare(data, raw, "ParkingOptions")
        return cls(
            free_parking_lot=_optional_bool(
                _read(data, "freeParkingLot", "ParkingOptions"),
                "ParkingOptions",
                "freeParkingLot",
            ),
            paid_parking_lot=_optional_bool(
                _read(data, "paidParkingLot", "ParkingOptions"),
                "ParkingOptions",
                "paidParkingLot",
            ),
            free_street_parking=_optional_bool(
                _read(data, "freeStreetParking", "ParkingOptions"),
                "ParkingOptions",
                "freeStreetParking",
            ),
            paid_street_parking=_optional_bool(
                _read(data, "paidStreetParking", "ParkingOptions"),
                "ParkingOptions",
                "paidStreetParking",
            ),
            valet_parking=_optional_bool(
                _read(data, "valetParking", "ParkingOptions"),
                "ParkingOptions",
                "valetParking",
            ),
            free_garage_parking=_optional_bool(
                _read(data, "freeGarageParking", "ParkingOptions"),
                "ParkingOptions",
                "freeGarageParking",
            ),
            paid_garage_parking=_optional_bool(
                _read(data, "paidGarageParking", "ParkingOptions"),
                "ParkingOptions",
                "paidGarageParking",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class AccessibilityOptions:
    """Accessibility options a place offers."""

    wheelchair_accessible_parking: Optional[bool] = None
    wheelchair_accessible_entrance: Optional[bool] = None
    wheelchair_accessible_restroom: Optional[bool] = None
    wheelchair_accessible_seating: Optional[bool] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "AccessibilityOptions":
        data, raw = _prepare(data, raw, "AccessibilityOptions")
        return cls(
            wheelchair_accessible_parking=_optional_bool(
                _read(data, "wheelchairAccessibleParking", "AccessibilityOptions"),
                "AccessibilityOptions",
                "wheelchairAccessibleParking",
            ),
            wheelchair_accessible_entrance=_optional_bool(
                _read(data, "wheelchairAccessibleEntrance", "AccessibilityOptions"),
                "AccessibilityOptions",
                "wheelchairAccessibleEntrance",
            ),
            wheelchair_accessible_restroom=_optional_bool(
                _read(data, "wheelchairAccessibleRestroom", "AccessibilityOptions"),
                "AccessibilityOptions",
                "wheelchairAccessibleRestroom",
            ),
            wheelchair_accessible_seating=_optional_bool(
                _read(data, "wheelchairAccessibleSeating", "AccessibilityOptions"),
                "AccessibilityOptions",
                "wheelchairAccessibleSeating",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class TimeZone:
    """The time zone of a place."""

    id: str = ""
    version: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "TimeZone":
        data, raw = _prepare(data, raw, "TimeZone")
        return cls(
            id=_as_str(_read_or(data, "id", "", "TimeZone"), "TimeZone", "id"),
            version=_as_str(_read(data, "version", "TimeZone"), "TimeZone", "version"),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class GenerativeSummary:
    """An AI generated overview of a place.

    Only the overview text is typed. The flag and disclosure leaves
    beside it stay in ``Place.raw``.
    """

    overview: Optional[LocalizedText] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "GenerativeSummary":
        data, raw = _prepare(data, raw, "GenerativeSummary")
        overview = _read(data, "overview", "GenerativeSummary")
        return cls(
            overview=LocalizedText.from_api(
                overview, _raw_subtree(raw, "overview", overview, "GenerativeSummary")
            )
            if _truthy(overview, "GenerativeSummary", "overview")
            else None,
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class ReviewSummary:
    """An AI generated summary of a place's reviews.

    Only the summary text is typed. The flag, disclosure and reviews
    link leaves beside it stay in ``Place.raw``.
    """

    text: Optional[LocalizedText] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "ReviewSummary":
        data, raw = _prepare(data, raw, "ReviewSummary")
        text = _read(data, "text", "ReviewSummary")
        return cls(
            text=LocalizedText.from_api(
                text,
                _raw_subtree(raw, "text", text, "ReviewSummary"),
            )
            if _truthy(text, "ReviewSummary", "text")
            else None,
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class ConsumerAlert:
    """A consumer alert about a place, with its headline and language.

    The single details object under the headline stays in raw. The
    overview is a plain string here, not a LocalizedText, because the
    wire carries the language as the sibling field below.
    """

    overview: str = ""
    language_code: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "ConsumerAlert":
        data, raw = _prepare(data, raw, "ConsumerAlert")
        return cls(
            overview=_as_str(
                _read_or(data, "overview", "", "ConsumerAlert"),
                "ConsumerAlert",
                "overview",
            ),
            language_code=_as_str(
                _read(data, "languageCode", "ConsumerAlert"),
                "ConsumerAlert",
                "languageCode",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class GoogleMapsLinks:
    """The Google Maps links for a place, beyond the single maps URI
    carried on the place itself."""

    directions_uri: Optional[str] = None
    place_uri: Optional[str] = None
    write_a_review_uri: Optional[str] = None
    reviews_uri: Optional[str] = None
    photos_uri: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "GoogleMapsLinks":
        data, raw = _prepare(data, raw, "GoogleMapsLinks")
        return cls(
            directions_uri=_as_str(
                _read(data, "directionsUri", "GoogleMapsLinks"),
                "GoogleMapsLinks",
                "directionsUri",
            ),
            place_uri=_as_str(
                _read(data, "placeUri", "GoogleMapsLinks"),
                "GoogleMapsLinks",
                "placeUri",
            ),
            write_a_review_uri=_as_str(
                _read(data, "writeAReviewUri", "GoogleMapsLinks"),
                "GoogleMapsLinks",
                "writeAReviewUri",
            ),
            reviews_uri=_as_str(
                _read(data, "reviewsUri", "GoogleMapsLinks"),
                "GoogleMapsLinks",
                "reviewsUri",
            ),
            photos_uri=_as_str(
                _read(data, "photosUri", "GoogleMapsLinks"),
                "GoogleMapsLinks",
                "photosUri",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Money:
    """An amount of money in a single currency.

    Units are an int64 the wire carries as a JSON string, decoded to
    an int here, and nanos is the sub unit component as a plain
    number.
    """

    currency_code: str = ""
    units: int = 0
    nanos: int = 0
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Money":
        data, raw = _prepare(data, raw, "Money")
        return cls(
            currency_code=_as_str(
                _read_or(data, "currencyCode", "", "Money"), "Money", "currencyCode"
            ),
            units=_as_wire_int(_read_or(data, "units", 0, "Money"), "Money", "units"),
            nanos=_as_int(_read_or(data, "nanos", 0, "Money"), "Money", "nanos"),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class PriceRange:
    """The price range of a place.

    An absent end price is an open ended range and reads None, never
    a zero Money.
    """

    start_price: Optional[Money] = None
    end_price: Optional[Money] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "PriceRange":
        data, raw = _prepare(data, raw, "PriceRange")
        start = _read(data, "startPrice", "PriceRange")
        end = _read(data, "endPrice", "PriceRange")
        return cls(
            start_price=Money.from_api(
                start,
                _raw_subtree(raw, "startPrice", start, "PriceRange"),
            )
            if _truthy(start, "PriceRange", "startPrice")
            else None,
            end_price=Money.from_api(
                end,
                _raw_subtree(raw, "endPrice", end, "PriceRange"),
            )
            if _truthy(end, "PriceRange", "endPrice")
            else None,
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class ConnectorAggregation:
    """One connector type inside an EV charging summary.

    ``type`` is the API's own field name and is kept as is. The
    availability timestamp stays an unparsed string, like every other
    timestamp in the model layer.
    """

    type: str = ""
    max_charge_rate_kw: Optional[float] = None
    count: Optional[int] = None
    available_count: Optional[int] = None
    out_of_service_count: Optional[int] = None
    availability_last_update_time: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "ConnectorAggregation":
        data, raw = _prepare(data, raw, "ConnectorAggregation")
        rate = _read(data, "maxChargeRateKw", "ConnectorAggregation")
        return cls(
            type=_as_str(
                _read_or(data, "type", "", "ConnectorAggregation"),
                "ConnectorAggregation",
                "type",
            ),
            max_charge_rate_kw=(
                _as_float(rate, "ConnectorAggregation", "maxChargeRateKw")
                if rate is not None
                else None
            ),
            count=_optional_int(
                _read(data, "count", "ConnectorAggregation"),
                "ConnectorAggregation",
                "count",
            ),
            available_count=_optional_int(
                _read(data, "availableCount", "ConnectorAggregation"),
                "ConnectorAggregation",
                "availableCount",
            ),
            out_of_service_count=_optional_int(
                _read(data, "outOfServiceCount", "ConnectorAggregation"),
                "ConnectorAggregation",
                "outOfServiceCount",
            ),
            availability_last_update_time=_as_str(
                _read(data, "availabilityLastUpdateTime", "ConnectorAggregation"),
                "ConnectorAggregation",
                "availabilityLastUpdateTime",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class EvChargeOptions:
    """The electric vehicle charging summary of a place."""

    connector_count: Optional[int] = None
    connector_aggregation: list[ConnectorAggregation] = field(
        default_factory=list
    )
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string(
            "EvChargeOptions",
            "connector_aggregation",
            self.connector_aggregation,
        )

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "EvChargeOptions":
        data, raw = _prepare(data, raw, "EvChargeOptions")
        return cls(
            connector_count=_optional_int(
                _read(data, "connectorCount", "EvChargeOptions"),
                "EvChargeOptions",
                "connectorCount",
            ),
            connector_aggregation=_model_elements(
                _read_or(data, "connectorAggregation", [], "EvChargeOptions"),
                "EvChargeOptions",
                "connectorAggregation",
                raw,
                ConnectorAggregation.from_api,
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Landmark:
    """A nearby landmark inside an address descriptor."""

    name: str = ""
    place_id: str = ""
    display_name: Optional[LocalizedText] = None
    types: list[str] = field(default_factory=list)
    spatial_relationship: Optional[str] = None
    straight_line_distance_meters: Optional[float] = None
    travel_distance_meters: Optional[float] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("Landmark", "types", self.types)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Landmark":
        data, raw = _prepare(data, raw, "Landmark")
        display = _read(data, "displayName", "Landmark")
        straight = _read(data, "straightLineDistanceMeters", "Landmark")
        travel = _read(data, "travelDistanceMeters", "Landmark")
        return cls(
            name=_as_str(_read_or(data, "name", "", "Landmark"), "Landmark", "name"),
            place_id=_as_str(
                _read_or(data, "placeId", "", "Landmark"),
                "Landmark",
                "placeId",
            ),
            display_name=LocalizedText.from_api(
                display, _raw_subtree(raw, "displayName", display, "Landmark")
            )
            if _truthy(display, "Landmark", "displayName")
            else None,
            types=_str_list(
                _read_or(data, "types", [], "Landmark"),
                "Landmark",
                "types",
            ),
            spatial_relationship=_as_str(
                _read(data, "spatialRelationship", "Landmark"),
                "Landmark",
                "spatialRelationship",
            ),
            straight_line_distance_meters=(
                _as_float(straight, "Landmark", "straightLineDistanceMeters")
                if straight is not None
                else None
            ),
            travel_distance_meters=(
                _as_float(travel, "Landmark", "travelDistanceMeters")
                if travel is not None
                else None
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Area:
    """An area containing an address, inside an address descriptor."""

    name: str = ""
    place_id: str = ""
    display_name: Optional[LocalizedText] = None
    containment: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Area":
        data, raw = _prepare(data, raw, "Area")
        display = _read(data, "displayName", "Area")
        return cls(
            name=_as_str(_read_or(data, "name", "", "Area"), "Area", "name"),
            place_id=_as_str(_read_or(data, "placeId", "", "Area"), "Area", "placeId"),
            display_name=LocalizedText.from_api(
                display, _raw_subtree(raw, "displayName", display, "Area")
            )
            if _truthy(display, "Area", "displayName")
            else None,
            containment=_as_str(
                _read(data, "containment", "Area"),
                "Area",
                "containment",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class AddressDescriptor:
    """Landmarks and areas describing where an address sits."""

    landmarks: list[Landmark] = field(default_factory=list)
    areas: list[Area] = field(default_factory=list)
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("AddressDescriptor", "landmarks", self.landmarks)
        _reject_bare_string("AddressDescriptor", "areas", self.areas)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "AddressDescriptor":
        data, raw = _prepare(data, raw, "AddressDescriptor")
        return cls(
            landmarks=_model_elements(
                _read_or(data, "landmarks", [], "AddressDescriptor"),
                "AddressDescriptor",
                "landmarks",
                raw,
                Landmark.from_api,
            ),
            areas=_model_elements(
                _read_or(data, "areas", [], "AddressDescriptor"),
                "AddressDescriptor",
                "areas",
                raw,
                Area.from_api,
            ),
            raw=raw,
        )


# Wire fidelity note (T19): public field names mirror the API's own
# names even where they shadow builtins (Place.id above all, and the
# various types fields). Renaming them would break the one-to-one
# mapping between model attributes and wire fields that callers rely
# on when reading raw payloads, so the shadowing is kept deliberately
# and no rename is planned.
@dataclass(frozen=True, slots=True)
class Place:
    """A single place, from search results or Place Details."""

    id: str
    name: str = ""
    display_name: Optional[LocalizedText] = None
    formatted_address: Optional[str] = None
    short_formatted_address: Optional[str] = None
    location: Optional[LatLng] = None
    types: list[str] = field(default_factory=list)
    primary_type: Optional[str] = None
    rating: Optional[float] = None
    user_rating_count: Optional[int] = None
    price_level: Optional[str] = None
    business_status: Optional[str] = None
    national_phone_number: Optional[str] = None
    international_phone_number: Optional[str] = None
    website_uri: Optional[str] = None
    google_maps_uri: Optional[str] = None
    opening_hours: Optional[OpeningHours] = None
    current_opening_hours: Optional[OpeningHours] = None
    current_secondary_opening_hours: list[OpeningHours] = field(
        default_factory=list
    )
    regular_secondary_opening_hours: list[OpeningHours] = field(
        default_factory=list
    )
    address_components: list[AddressComponent] = field(default_factory=list)
    plus_code: Optional[PlusCode] = None
    viewport: Optional[Viewport] = None
    postal_address: Optional[PostalAddress] = None
    adr_format_address: Optional[str] = None
    primary_type_display_name: Optional[LocalizedText] = None
    google_maps_type_label: Optional[LocalizedText] = None
    editorial_summary: Optional[LocalizedText] = None
    icon_mask_base_uri: Optional[str] = None
    icon_background_color: Optional[str] = None
    opening_date: Optional[Date] = None
    utc_offset_minutes: Optional[int] = None
    pure_service_area_business: Optional[bool] = None
    moved_place: Optional[str] = None
    moved_place_id: Optional[str] = None
    photos: list[Photo] = field(default_factory=list)
    attributions: list[Attribution] = field(default_factory=list)
    reviews: list[Review] = field(default_factory=list)
    takeout: Optional[bool] = None
    delivery: Optional[bool] = None
    dine_in: Optional[bool] = None
    curbside_pickup: Optional[bool] = None
    reservable: Optional[bool] = None
    serves_breakfast: Optional[bool] = None
    serves_lunch: Optional[bool] = None
    serves_dinner: Optional[bool] = None
    serves_beer: Optional[bool] = None
    serves_wine: Optional[bool] = None
    serves_brunch: Optional[bool] = None
    serves_vegetarian_food: Optional[bool] = None
    outdoor_seating: Optional[bool] = None
    live_music: Optional[bool] = None
    menu_for_children: Optional[bool] = None
    serves_cocktails: Optional[bool] = None
    serves_dessert: Optional[bool] = None
    serves_coffee: Optional[bool] = None
    good_for_children: Optional[bool] = None
    allows_dogs: Optional[bool] = None
    restroom: Optional[bool] = None
    good_for_groups: Optional[bool] = None
    good_for_watching_sports: Optional[bool] = None
    payment_options: Optional[PaymentOptions] = None
    parking_options: Optional[ParkingOptions] = None
    accessibility_options: Optional[AccessibilityOptions] = None
    time_zone: Optional[TimeZone] = None
    generative_summary: Optional[GenerativeSummary] = None
    review_summary: Optional[ReviewSummary] = None
    consumer_alert: Optional[ConsumerAlert] = None
    google_maps_links: Optional[GoogleMapsLinks] = None
    price_range: Optional[PriceRange] = None
    ev_charge_options: Optional[EvChargeOptions] = None
    address_descriptor: Optional[AddressDescriptor] = None
    #: The full response payload for this place, including any fields this
    #: client version does not model yet. A deep copy of the payload, or
    #: at the top of a client call the parsed body itself, so it shares
    #: no mutable state with the caller's dict. Excluded from repr and
    #: equality, which are about the modelled fields.
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("Place", "types", self.types)
        _reject_bare_string("Place", "address_components", self.address_components)
        _reject_bare_string("Place", "photos", self.photos)
        _reject_bare_string("Place", "attributions", self.attributions)
        _reject_bare_string(
            "Place",
            "current_secondary_opening_hours",
            self.current_secondary_opening_hours,
        )
        _reject_bare_string(
            "Place",
            "regular_secondary_opening_hours",
            self.regular_secondary_opening_hours,
        )
        _reject_bare_string("Place", "reviews", self.reviews)

    @property
    def display_text(self) -> Optional[str]:
        """The display name as a plain string, when present."""
        return self.display_name.text if self.display_name else None

    @property
    def regular_opening_hours(self) -> Optional[OpeningHours]:
        """Alias for ``opening_hours`` under its wire name,
        ``regularOpeningHours``."""
        return self.opening_hours

    def to_legacy_details(self) -> dict[str, Any]:
        """Convert this place into a legacy Place Details ``result`` dict."""
        from .legacy import to_legacy_details

        return to_legacy_details(self)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Place":
        data, raw = _prepare(data, raw, "Place")
        display = _read(data, "displayName", "Place")
        location = _read(data, "location", "Place")
        hours = _read(data, "regularOpeningHours", "Place")
        current_hours = _read(data, "currentOpeningHours", "Place")
        plus_code = _read(data, "plusCode", "Place")
        viewport = _read(data, "viewport", "Place")
        postal = _read(data, "postalAddress", "Place")
        type_display = _read(data, "primaryTypeDisplayName", "Place")
        type_label = _read(data, "googleMapsTypeLabel", "Place")
        summary = _read(data, "editorialSummary", "Place")
        opening = _read(data, "openingDate", "Place")
        payment = _read(data, "paymentOptions", "Place")
        parking = _read(data, "parkingOptions", "Place")
        accessibility = _read(data, "accessibilityOptions", "Place")
        time_zone = _read(data, "timeZone", "Place")
        generative = _read(data, "generativeSummary", "Place")
        review_summary = _read(data, "reviewSummary", "Place")
        alert = _read(data, "consumerAlert", "Place")
        links = _read(data, "googleMapsLinks", "Place")
        price_range = _read(data, "priceRange", "Place")
        ev = _read(data, "evChargeOptions", "Place")
        descriptor = _read(data, "addressDescriptor", "Place")
        name_value = _as_str(_read_or(data, "name", "", "Place"), "Place", "name")
        place_id = _as_str(_read(data, "id", "Place"), "Place", "id")
        if not _truthy(place_id, "Place", "id"):
            # The one truthiness evaluation the old or form made
            # itself, asked through the guard, so a decoded id
            # whose truthiness raises converts like every other
            # read. A falsy answer still falls to the derivation,
            # followed as sent.
            place_id = _place_id_from_name(name_value)
        if not _truthy(data, "Place"):
            # An empty payload is a truncated or wrong response, not a
            # place; a payload that merely lacks an id (a field mask
            # that did not request one) still decodes, with id "".
            raise DecodeError(
                "Place payload is empty; refusing to fabricate an "
                "empty place from it"
            )
        rating = _read(data, "rating", "Place")
        user_rating_count = _read(data, "userRatingCount", "Place")
        return cls(
            id=place_id,
            name=name_value,
            display_name=LocalizedText.from_api(
                display, _raw_subtree(raw, "displayName", display, "Place")
            )
            if _truthy(display, "Place", "displayName")
            else None,
            formatted_address=_as_str(
                _read(data, "formattedAddress", "Place"), "Place", "formattedAddress"
            ),
            short_formatted_address=_as_str(
                _read(data, "shortFormattedAddress", "Place"),
                "Place",
                "shortFormattedAddress",
            ),
            location=LatLng.from_api(
                location, _raw_subtree(raw, "location", location, "Place")
            )
            if _truthy(location, "Place", "location")
            else None,
            types=_str_list(_read_or(data, "types", [], "Place"), "Place", "types"),
            primary_type=_as_str(
                _read(data, "primaryType", "Place"), "Place", "primaryType"
            ),
            rating=(
                _as_float(rating, "Place", "rating") if rating is not None else None
            ),
            user_rating_count=(
                _as_int(user_rating_count, "Place", "userRatingCount")
                if user_rating_count is not None
                else None
            ),
            price_level=_as_str(
                _read(data, "priceLevel", "Place"),
                "Place",
                "priceLevel",
            ),
            business_status=_as_str(
                _read(data, "businessStatus", "Place"), "Place", "businessStatus"
            ),
            national_phone_number=_as_str(
                _read(data, "nationalPhoneNumber", "Place"),
                "Place",
                "nationalPhoneNumber",
            ),
            international_phone_number=_as_str(
                _read(data, "internationalPhoneNumber", "Place"),
                "Place",
                "internationalPhoneNumber",
            ),
            website_uri=_as_str(
                _read(data, "websiteUri", "Place"),
                "Place",
                "websiteUri",
            ),
            google_maps_uri=_as_str(
                _read(data, "googleMapsUri", "Place"), "Place", "googleMapsUri"
            ),
            opening_hours=OpeningHours.from_api(
                hours, _raw_subtree(raw, "regularOpeningHours", hours, "Place")
            )
            if _truthy(hours, "Place", "regularOpeningHours")
            else None,
            current_opening_hours=(
                OpeningHours.from_api(
                    current_hours,
                    _raw_subtree(raw, "currentOpeningHours", current_hours, "Place"),
                )
                if _truthy(current_hours, "Place", "currentOpeningHours")
                else None
            ),
            current_secondary_opening_hours=_model_elements(
                _read_or(data, "currentSecondaryOpeningHours", [], "Place"),
                "Place",
                "currentSecondaryOpeningHours",
                raw,
                OpeningHours.from_api,
            ),
            regular_secondary_opening_hours=_model_elements(
                _read_or(data, "regularSecondaryOpeningHours", [], "Place"),
                "Place",
                "regularSecondaryOpeningHours",
                raw,
                OpeningHours.from_api,
            ),
            address_components=_model_elements(
                _read_or(data, "addressComponents", [], "Place"),
                "Place",
                "addressComponents",
                raw,
                AddressComponent.from_api,
            ),
            plus_code=PlusCode.from_api(
                plus_code, _raw_subtree(raw, "plusCode", plus_code, "Place")
            )
            if _truthy(plus_code, "Place", "plusCode")
            else None,
            viewport=Viewport.from_api(
                viewport, _raw_subtree(raw, "viewport", viewport, "Place")
            )
            if _truthy(viewport, "Place", "viewport")
            else None,
            postal_address=PostalAddress.from_api(
                postal, _raw_subtree(raw, "postalAddress", postal, "Place")
            )
            if _truthy(postal, "Place", "postalAddress")
            else None,
            adr_format_address=_as_str(
                _read(data, "adrFormatAddress", "Place"), "Place", "adrFormatAddress"
            ),
            primary_type_display_name=(
                LocalizedText.from_api(
                    type_display,
                    _raw_subtree(raw, "primaryTypeDisplayName", type_display, "Place"),
                )
                if _truthy(type_display, "Place", "primaryTypeDisplayName")
                else None
            ),
            google_maps_type_label=(
                LocalizedText.from_api(
                    type_label,
                    _raw_subtree(raw, "googleMapsTypeLabel", type_label, "Place"),
                )
                if _truthy(type_label, "Place", "googleMapsTypeLabel")
                else None
            ),
            editorial_summary=(
                LocalizedText.from_api(
                    summary, _raw_subtree(raw, "editorialSummary", summary, "Place")
                )
                if _truthy(summary, "Place", "editorialSummary")
                else None
            ),
            icon_mask_base_uri=_as_str(
                _read(data, "iconMaskBaseUri", "Place"), "Place", "iconMaskBaseUri"
            ),
            icon_background_color=_as_str(
                _read(data, "iconBackgroundColor", "Place"),
                "Place",
                "iconBackgroundColor",
            ),
            opening_date=Date.from_api(
                opening, _raw_subtree(raw, "openingDate", opening, "Place")
            )
            if _truthy(opening, "Place", "openingDate")
            else None,
            utc_offset_minutes=_optional_int(
                _read(data, "utcOffsetMinutes", "Place"), "Place", "utcOffsetMinutes"
            ),
            pure_service_area_business=_optional_bool(
                _read(data, "pureServiceAreaBusiness", "Place"),
                "Place",
                "pureServiceAreaBusiness",
            ),
            moved_place=_as_str(
                _read(data, "movedPlace", "Place"),
                "Place",
                "movedPlace",
            ),
            moved_place_id=_as_str(
                _read(data, "movedPlaceId", "Place"), "Place", "movedPlaceId"
            ),
            photos=_model_elements(
                _read_or(data, "photos", [], "Place"),
                "Place",
                "photos",
                raw,
                Photo.from_api,
            ),
            attributions=_model_elements(
                _read_or(data, "attributions", [], "Place"),
                "Place",
                "attributions",
                raw,
                Attribution.from_api,
            ),
            reviews=_model_elements(
                _read_or(data, "reviews", [], "Place"),
                "Place",
                "reviews",
                raw,
                Review.from_api,
            ),
            takeout=_optional_bool(_read(data, "takeout", "Place"), "Place", "takeout"),
            delivery=_optional_bool(
                _read(data, "delivery", "Place"),
                "Place",
                "delivery",
            ),
            dine_in=_optional_bool(_read(data, "dineIn", "Place"), "Place", "dineIn"),
            curbside_pickup=_optional_bool(
                _read(data, "curbsidePickup", "Place"), "Place", "curbsidePickup"
            ),
            reservable=_optional_bool(
                _read(data, "reservable", "Place"), "Place", "reservable"
            ),
            serves_breakfast=_optional_bool(
                _read(data, "servesBreakfast", "Place"), "Place", "servesBreakfast"
            ),
            serves_lunch=_optional_bool(
                _read(data, "servesLunch", "Place"), "Place", "servesLunch"
            ),
            serves_dinner=_optional_bool(
                _read(data, "servesDinner", "Place"), "Place", "servesDinner"
            ),
            serves_beer=_optional_bool(
                _read(data, "servesBeer", "Place"), "Place", "servesBeer"
            ),
            serves_wine=_optional_bool(
                _read(data, "servesWine", "Place"), "Place", "servesWine"
            ),
            serves_brunch=_optional_bool(
                _read(data, "servesBrunch", "Place"), "Place", "servesBrunch"
            ),
            serves_vegetarian_food=_optional_bool(
                _read(data, "servesVegetarianFood", "Place"),
                "Place",
                "servesVegetarianFood",
            ),
            outdoor_seating=_optional_bool(
                _read(data, "outdoorSeating", "Place"), "Place", "outdoorSeating"
            ),
            live_music=_optional_bool(
                _read(data, "liveMusic", "Place"), "Place", "liveMusic"
            ),
            menu_for_children=_optional_bool(
                _read(data, "menuForChildren", "Place"), "Place", "menuForChildren"
            ),
            serves_cocktails=_optional_bool(
                _read(data, "servesCocktails", "Place"), "Place", "servesCocktails"
            ),
            serves_dessert=_optional_bool(
                _read(data, "servesDessert", "Place"), "Place", "servesDessert"
            ),
            serves_coffee=_optional_bool(
                _read(data, "servesCoffee", "Place"), "Place", "servesCoffee"
            ),
            good_for_children=_optional_bool(
                _read(data, "goodForChildren", "Place"), "Place", "goodForChildren"
            ),
            allows_dogs=_optional_bool(
                _read(data, "allowsDogs", "Place"), "Place", "allowsDogs"
            ),
            restroom=_optional_bool(
                _read(data, "restroom", "Place"),
                "Place",
                "restroom",
            ),
            good_for_groups=_optional_bool(
                _read(data, "goodForGroups", "Place"), "Place", "goodForGroups"
            ),
            good_for_watching_sports=_optional_bool(
                _read(data, "goodForWatchingSports", "Place"),
                "Place",
                "goodForWatchingSports",
            ),
            payment_options=(
                PaymentOptions.from_api(
                    payment, _raw_subtree(raw, "paymentOptions", payment, "Place")
                )
                if _truthy(payment, "Place", "paymentOptions")
                else None
            ),
            parking_options=(
                ParkingOptions.from_api(
                    parking, _raw_subtree(raw, "parkingOptions", parking, "Place")
                )
                if _truthy(parking, "Place", "parkingOptions")
                else None
            ),
            accessibility_options=(
                AccessibilityOptions.from_api(
                    accessibility,
                    _raw_subtree(raw, "accessibilityOptions", accessibility, "Place"),
                )
                if _truthy(accessibility, "Place", "accessibilityOptions")
                else None
            ),
            time_zone=TimeZone.from_api(
                time_zone, _raw_subtree(raw, "timeZone", time_zone, "Place")
            )
            if _truthy(time_zone, "Place", "timeZone")
            else None,
            generative_summary=(
                GenerativeSummary.from_api(
                    generative,
                    _raw_subtree(raw, "generativeSummary", generative, "Place"),
                )
                if _truthy(generative, "Place", "generativeSummary")
                else None
            ),
            review_summary=(
                ReviewSummary.from_api(
                    review_summary,
                    _raw_subtree(raw, "reviewSummary", review_summary, "Place"),
                )
                if _truthy(review_summary, "Place", "reviewSummary")
                else None
            ),
            consumer_alert=ConsumerAlert.from_api(
                alert, _raw_subtree(raw, "consumerAlert", alert, "Place")
            )
            if _truthy(alert, "Place", "consumerAlert")
            else None,
            google_maps_links=(
                GoogleMapsLinks.from_api(
                    links, _raw_subtree(raw, "googleMapsLinks", links, "Place")
                )
                if _truthy(links, "Place", "googleMapsLinks")
                else None
            ),
            price_range=PriceRange.from_api(
                price_range, _raw_subtree(raw, "priceRange", price_range, "Place")
            )
            if _truthy(price_range, "Place", "priceRange")
            else None,
            ev_charge_options=EvChargeOptions.from_api(
                ev, _raw_subtree(raw, "evChargeOptions", ev, "Place")
            )
            if _truthy(ev, "Place", "evChargeOptions")
            else None,
            address_descriptor=(
                AddressDescriptor.from_api(
                    descriptor,
                    _raw_subtree(raw, "addressDescriptor", descriptor, "Place"),
                )
                if _truthy(descriptor, "Place", "addressDescriptor")
                else None
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Leg:
    """One leg of a routing summary.

    The duration stays the wire string and is never parsed into an
    interval, because the string carries routing semantics of its own.
    """

    duration: str = ""
    distance_meters: Optional[int] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Leg":
        data, raw = _prepare(data, raw, "Leg")
        return cls(
            duration=_as_str(_read_or(data, "duration", "", "Leg"), "Leg", "duration"),
            distance_meters=_optional_int(
                _read(data, "distanceMeters", "Leg"), "Leg", "distanceMeters"
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class RoutingSummary:
    """A routing summary for a search result."""

    legs: list[Leg] = field(default_factory=list)
    directions_uri: Optional[str] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("RoutingSummary", "legs", self.legs)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "RoutingSummary":
        data, raw = _prepare(data, raw, "RoutingSummary")
        return cls(
            legs=_model_elements(
                _read_or(data, "legs", [], "RoutingSummary"),
                "RoutingSummary",
                "legs",
                raw,
                Leg.from_api,
            ),
            directions_uri=_as_str(
                _read(data, "directionsUri", "RoutingSummary"),
                "RoutingSummary",
                "directionsUri",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class TextSearchResult:
    """One page of Text Search results."""

    places: list[Place]
    #: Pass back as ``page_token`` to fetch the next page, when present.
    next_page_token: Optional[str] = None
    #: Link to run the same query on Google Maps. Present only when the
    #: ``searchUri`` field was requested through the field mask.
    search_uri: Optional[str] = None
    #: Routing summaries, one per place, when requested through the field
    #: mask and routing parameters were supplied. Typed since round 6.
    #: The untyped dict form stays reachable through ``raw``.
    routing_summaries: list[RoutingSummary] = field(default_factory=list)
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("TextSearchResult", "places", self.places)
        _reject_bare_string(
            "TextSearchResult", "routing_summaries", self.routing_summaries
        )

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "TextSearchResult":
        data, raw = _prepare(data, raw, "TextSearchResult")
        return cls(
            places=_model_elements(
                _read_or(data, "places", [], "TextSearchResult"),
                "TextSearchResult",
                "places",
                raw,
                Place.from_api,
            ),
            next_page_token=_as_str(
                _read(data, "nextPageToken", "TextSearchResult"),
                "TextSearchResult",
                "nextPageToken",
            ),
            search_uri=_as_str(
                _read(data, "searchUri", "TextSearchResult"),
                "TextSearchResult",
                "searchUri",
            ),
            routing_summaries=_model_elements(
                _read_or(data, "routingSummaries", [], "TextSearchResult"),
                "TextSearchResult",
                "routingSummaries",
                raw,
                RoutingSummary.from_api,
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class NearbySearchResult:
    """Nearby Search results (the API returns at most one page).

    There is deliberately no ``next_page_token`` here. The Places API
    does not paginate Nearby Search; the Rust response type is shared
    with Text Search, which is the only reason the field exists at the
    wire layer at all.
    """

    places: list[Place]
    #: Routing summaries, one per place, when requested through the field
    #: mask and routing parameters were supplied.
    routing_summaries: list[RoutingSummary] = field(default_factory=list)
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("NearbySearchResult", "places", self.places)
        _reject_bare_string(
            "NearbySearchResult", "routing_summaries", self.routing_summaries
        )

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "NearbySearchResult":
        data, raw = _prepare(data, raw, "NearbySearchResult")
        return cls(
            places=_model_elements(
                _read_or(data, "places", [], "NearbySearchResult"),
                "NearbySearchResult",
                "places",
                raw,
                Place.from_api,
            ),
            routing_summaries=_model_elements(
                _read_or(data, "routingSummaries", [], "NearbySearchResult"),
                "NearbySearchResult",
                "routingSummaries",
                raw,
                RoutingSummary.from_api,
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class StringMatch:
    """A substring match range inside an autocomplete text."""

    start_offset: Optional[int] = None
    end_offset: Optional[int] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "StringMatch":
        data, raw = _prepare(data, raw, "StringMatch")
        return cls(
            start_offset=_optional_int(
                _read(data, "startOffset", "StringMatch"),
                "StringMatch",
                "startOffset",
            ),
            end_offset=_optional_int(
                _read(data, "endOffset", "StringMatch"),
                "StringMatch",
                "endOffset",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class FormattedText:
    """Text with match ranges, as returned by Autocomplete."""

    text: str = ""
    matches: list[StringMatch] = field(default_factory=list)
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("FormattedText", "matches", self.matches)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "FormattedText":
        data, raw = _prepare(data, raw, "FormattedText")
        return cls(
            text=_as_str(
                _read_or(data, "text", "", "FormattedText"),
                "FormattedText",
                "text",
            ),
            matches=_model_elements(
                _read_or(data, "matches", [], "FormattedText"),
                "FormattedText",
                "matches",
                raw,
                StringMatch.from_api,
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class PlacePrediction:
    """A predicted place from Autocomplete."""

    place_id: str
    #: Resource name of the suggested place, for example
    #: ``places/ChIJrTLr-GyuEmsRBfy61i59si0``.
    place: str = ""
    text: Optional[FormattedText] = None
    main_text: Optional[FormattedText] = None
    secondary_text: Optional[FormattedText] = None
    types: list[str] = field(default_factory=list)
    distance_meters: Optional[int] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("PlacePrediction", "types", self.types)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "PlacePrediction":
        data, raw = _prepare(data, raw, "PlacePrediction")
        text = _read(data, "text", "PlacePrediction")
        structured = _read(data, "structuredFormat", "PlacePrediction")
        if not _truthy(structured, "PlacePrediction", "structuredFormat"):
            structured = {}
        if not isinstance(structured, dict):
            raise DecodeError(
                "PlacePrediction payload key 'structuredFormat' is "
                f"not an object: {_safe_repr(structured)}"
            )
        raw_structured = _raw_subtree(
            raw,
            "structuredFormat",
            structured,
            "PlacePrediction",
        )
        main = _read(structured, "mainText", "PlacePrediction")
        secondary = _read(structured, "secondaryText", "PlacePrediction")
        return cls(
            place_id=_as_str(
                _read_or(data, "placeId", "", "PlacePrediction"),
                "PlacePrediction",
                "placeId",
            ),
            place=_as_str(
                _read_or(data, "place", "", "PlacePrediction"),
                "PlacePrediction",
                "place",
            ),
            text=FormattedText.from_api(
                text,
                _raw_subtree(raw, "text", text, "PlacePrediction"),
            )
            if _truthy(text, "PlacePrediction", "text")
            else None,
            main_text=FormattedText.from_api(
                main, _raw_subtree(raw_structured, "mainText", main, "PlacePrediction")
            )
            if _truthy(main, "PlacePrediction", "mainText")
            else None,
            secondary_text=FormattedText.from_api(
                secondary,
                _raw_subtree(
                    raw_structured,
                    "secondaryText",
                    secondary,
                    "PlacePrediction",
                ),
            )
            if _truthy(secondary, "PlacePrediction", "secondaryText")
            else None,
            types=_str_list(
                _read_or(data, "types", [], "PlacePrediction"),
                "PlacePrediction",
                "types",
            ),
            distance_meters=_optional_int(
                _read(data, "distanceMeters", "PlacePrediction"),
                "PlacePrediction",
                "distanceMeters",
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class QueryPrediction:
    """A predicted search query from Autocomplete, returned when
    ``include_query_predictions`` is set."""

    text: Optional[FormattedText] = None
    main_text: Optional[FormattedText] = None
    secondary_text: Optional[FormattedText] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "QueryPrediction":
        data, raw = _prepare(data, raw, "QueryPrediction")
        text = _read(data, "text", "QueryPrediction")
        structured = _read(data, "structuredFormat", "QueryPrediction")
        if not _truthy(structured, "QueryPrediction", "structuredFormat"):
            structured = {}
        if not isinstance(structured, dict):
            raise DecodeError(
                "QueryPrediction payload key 'structuredFormat' is "
                f"not an object: {_safe_repr(structured)}"
            )
        raw_structured = _raw_subtree(
            raw,
            "structuredFormat",
            structured,
            "QueryPrediction",
        )
        main = _read(structured, "mainText", "QueryPrediction")
        secondary = _read(structured, "secondaryText", "QueryPrediction")
        return cls(
            text=FormattedText.from_api(
                text,
                _raw_subtree(raw, "text", text, "QueryPrediction"),
            )
            if _truthy(text, "QueryPrediction", "text")
            else None,
            main_text=FormattedText.from_api(
                main, _raw_subtree(raw_structured, "mainText", main, "QueryPrediction")
            )
            if _truthy(main, "QueryPrediction", "mainText")
            else None,
            secondary_text=FormattedText.from_api(
                secondary,
                _raw_subtree(
                    raw_structured,
                    "secondaryText",
                    secondary,
                    "QueryPrediction",
                ),
            )
            if _truthy(secondary, "QueryPrediction", "secondaryText")
            else None,
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class Suggestion:
    """One autocomplete suggestion.

    ``place_prediction`` is set for place suggestions and
    ``query_prediction`` for query suggestions; the full payload is
    preserved on ``raw`` either way.
    """

    place_prediction: Optional[PlacePrediction] = None
    query_prediction: Optional[QueryPrediction] = None
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "Suggestion":
        data, raw = _prepare(data, raw, "Suggestion")
        prediction = _read(data, "placePrediction", "Suggestion")
        query = _read(data, "queryPrediction", "Suggestion")
        return cls(
            place_prediction=PlacePrediction.from_api(
                prediction,
                _raw_subtree(raw, "placePrediction", prediction, "Suggestion"),
            )
            if _truthy(prediction, "Suggestion", "placePrediction")
            else None,
            query_prediction=QueryPrediction.from_api(
                query, _raw_subtree(raw, "queryPrediction", query, "Suggestion")
            )
            if _truthy(query, "Suggestion", "queryPrediction")
            else None,
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class AutocompleteResult:
    """Autocomplete suggestions for one input."""

    suggestions: list[Suggestion]
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    def __post_init__(self) -> None:
        _reject_bare_string("AutocompleteResult", "suggestions", self.suggestions)

    @property
    def place_predictions(self) -> list[PlacePrediction]:
        """Just the place predictions, skipping any other suggestion kinds."""
        return [s.place_prediction for s in self.suggestions if s.place_prediction]

    @property
    def query_predictions(self) -> list[QueryPrediction]:
        """Just the query predictions, skipping any other suggestion kinds."""
        return [s.query_prediction for s in self.suggestions if s.query_prediction]

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "AutocompleteResult":
        data, raw = _prepare(data, raw, "AutocompleteResult")
        return cls(
            suggestions=_model_elements(
                _read_or(data, "suggestions", [], "AutocompleteResult"),
                "AutocompleteResult",
                "suggestions",
                raw,
                Suggestion.from_api,
            ),
            raw=raw,
        )


@dataclass(frozen=True, slots=True)
class PhotoMedia:
    """Downloaded photo bytes from the photo media endpoint."""

    #: The image bytes; excluded from repr so printing a result does
    #: not dump the payload.
    content: bytes = field(repr=False)
    content_type: Optional[str] = None

    def save(self, path: str | Path) -> Path:
        """Write the photo to ``path`` and return the path.

        An existing file at ``path`` is overwritten. The parent
        directory must already exist.

        The write is a single non-atomic write. A save refused
        part way leaves what was written at ``path``, so a write
        refused before any bytes land leaves a zero byte file and
        a write refused part way through leaves the bytes written
        so far. An existing file is truncated before the write
        begins, so a refused save can leave the target shorter
        than the file it replaced.

        Filesystem failures raise the ``OSError`` family, by
        design. Saving is a local file operation rather than an
        API call, so it sits outside the ``PlacesError``
        hierarchy, the way other local operations in Python keep
        their own error families.
        """
        target = Path(path)
        target.write_bytes(self.content)
        return target


@dataclass(frozen=True, slots=True)
class PhotoUriResult:
    """The photo media endpoint's JSON form, returned on request instead
    of following its redirect.

    Returned by ``place_photo`` when ``skip_http_redirect`` is set.
    ``photo_uri`` is short lived. Render or fetch it promptly. The
    full JSON form the endpoint returned is preserved on ``raw``,
    including any fields this client version does not model yet.
    """

    #: The signed photo URI; excluded from repr so printing a result
    #: does not write the short lived bearer capability into a log
    #: (R18-A7). The bytes model takes the same care with its content.
    photo_uri: str = field(repr=False)
    name: str = ""
    raw: dict[str, Any] = field(default_factory=dict, repr=False, compare=False)

    @classmethod
    @_rooted_decode
    def from_api(
        cls, data: dict[str, Any], raw: Optional[dict[str, Any]] = None
    ) -> "PhotoUriResult":
        data, raw = _prepare(data, raw, "PhotoUriResult")
        return cls(
            photo_uri=_as_str(
                _read_or(data, "photoUri", "", "PhotoUriResult"),
                "PhotoUriResult",
                "photoUri",
            ),
            name=_as_str(
                _read_or(data, "name", "", "PhotoUriResult"),
                "PhotoUriResult",
                "name",
            ),
            raw=raw,
        )


__all__ = [
    "AccessibilityOptions",
    "AddressComponent",
    "AddressDescriptor",
    "Area",
    "Attribution",
    "AuthorAttribution",
    "AutocompleteResult",
    "ConnectorAggregation",
    "ConsumerAlert",
    "Date",
    "EvChargeOptions",
    "FormattedText",
    "GenerativeSummary",
    "GoogleMapsLinks",
    "Landmark",
    "LatLng",
    "Leg",
    "LocalizedText",
    "Money",
    "NearbySearchResult",
    "OpeningHours",
    "OpeningPoint",
    "ParkingOptions",
    "PaymentOptions",
    "Period",
    "Photo",
    "PhotoMedia",
    "PhotoUriResult",
    "Place",
    "PlacePrediction",
    "PlusCode",
    "PostalAddress",
    "PriceRange",
    "QueryPrediction",
    "Review",
    "ReviewSummary",
    "RoutingSummary",
    "SpecialDay",
    "StringMatch",
    "Suggestion",
    "TextSearchResult",
    "TimeZone",
    "Viewport",
]
