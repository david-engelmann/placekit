"""Field masks, a first-class part of the Places API (New) protocol.

Every response field must be requested through the ``X-Goog-FieldMask``
header, and billing follows the highest SKU tier among the fields you ask
for. Pass a ``FieldMask`` (or any iterable of path strings) as ``fields``
to search, details, and autocomplete calls.

Cost-safe defaults: when ``fields`` is omitted on ``text_search``,
``nearby_search``, or ``place_details``, placekit sends an IDs-Only mask
(``places.id,places.name,nextPageToken`` for text search,
``places.id,places.name`` for nearby search, and ``id,name`` for place
details) so omitting ``fields`` never triggers unexpected Enterprise or
Atmosphere billing. Use the named tier presets (for example
``FieldMask.details_pro()``, ``FieldMask.details_enterprise()``,
``FieldMask.search_enterprise()``) or build an explicit ``FieldMask``
when you want richer fields, and inspect cost impact locally with
``mask_tier(fields)`` or ``mask.billing_tier``.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from typing import Any, Iterable, Optional, Tuple, Union

from . import _placekit
from ._guarded import (
    MAX_MATERIALIZED_ITEMS,
    _materialize_bounded,
    _safe_repr,
)
from .exceptions import ConfigError

#: Default paths requested by text_search when no fields are given (IDs Only).
TEXT_SEARCH_FIELDS: Tuple[str, ...] = (
    "places.id",
    "places.name",
    "nextPageToken",
)

#: Default paths requested by nearby_search when no fields are given.
NEARBY_SEARCH_FIELDS: Tuple[str, ...] = (
    "places.id",
    "places.name",
)

#: Default paths requested by place_details when no fields are given (IDs Only).
PLACE_DETAILS_FIELDS: Tuple[str, ...] = (
    "id",
    "name",
)

#: IDs Only search paths.
SEARCH_IDS_ONLY_FIELDS: Tuple[str, ...] = TEXT_SEARCH_FIELDS

#: Essentials search paths (identity + address and location; note search
#: endpoints bill address and location under the Pro SKU).
SEARCH_ESSENTIALS_FIELDS: Tuple[str, ...] = (
    "places.id",
    "places.name",
    "places.formattedAddress",
    "places.location",
    "places.types",
    "places.viewport",
    "nextPageToken",
)

#: Pro tier search paths.
SEARCH_PRO_FIELDS: Tuple[str, ...] = (
    "places.id",
    "places.name",
    "places.displayName",
    "places.formattedAddress",
    "places.location",
    "places.types",
    "places.primaryType",
    "places.businessStatus",
    "places.photos",
    "nextPageToken",
)

#: Enterprise tier search paths (adds rating, user rating count, price level).
SEARCH_ENTERPRISE_FIELDS: Tuple[str, ...] = (
    "places.id",
    "places.name",
    "places.displayName",
    "places.formattedAddress",
    "places.location",
    "places.rating",
    "places.userRatingCount",
    "places.types",
    "places.primaryType",
    "places.priceLevel",
    "places.businessStatus",
    "places.photos",
    "nextPageToken",
)

#: Enterprise + Atmosphere tier search paths.
SEARCH_ATMOSPHERE_FIELDS: Tuple[str, ...] = (
    "places.id",
    "places.name",
    "places.displayName",
    "places.formattedAddress",
    "places.location",
    "places.rating",
    "places.userRatingCount",
    "places.types",
    "places.primaryType",
    "places.priceLevel",
    "places.businessStatus",
    "places.photos",
    "places.reviews",
    "places.editorialSummary",
    "places.outdoorSeating",
    "places.reservable",
    "nextPageToken",
)

#: IDs Only Place Details paths.
DETAILS_IDS_ONLY_FIELDS: Tuple[str, ...] = PLACE_DETAILS_FIELDS

#: Essentials Place Details paths (identity + structured address/geometry).
DETAILS_ESSENTIALS_FIELDS: Tuple[str, ...] = (
    "id",
    "name",
    "formattedAddress",
    "shortFormattedAddress",
    "location",
    "types",
    "addressComponents",
    "adrFormatAddress",
    "plusCode",
    "postalAddress",
    "viewport",
    "addressDescriptor",
)

#: Pro Place Details paths.
DETAILS_PRO_FIELDS: Tuple[str, ...] = (
    "id",
    "name",
    "displayName",
    "formattedAddress",
    "shortFormattedAddress",
    "location",
    "types",
    "primaryType",
    "primaryTypeDisplayName",
    "businessStatus",
    "photos",
    "googleMapsUri",
    "googleMapsLinks",
    "googleMapsTypeLabel",
    "iconMaskBaseUri",
    "iconBackgroundColor",
    "openingDate",
    "utcOffsetMinutes",
    "timeZone",
    "pureServiceAreaBusiness",
    "movedPlace",
    "movedPlaceId",
    "addressComponents",
    "adrFormatAddress",
    "plusCode",
    "postalAddress",
    "viewport",
    "attributions",
    "consumerAlert",
    "accessibilityOptions",
    "addressDescriptor",
)

#: Enterprise Place Details paths.
DETAILS_ENTERPRISE_FIELDS: Tuple[str, ...] = (
    "id",
    "name",
    "displayName",
    "formattedAddress",
    "shortFormattedAddress",
    "location",
    "rating",
    "userRatingCount",
    "types",
    "primaryType",
    "primaryTypeDisplayName",
    "priceLevel",
    "priceRange",
    "businessStatus",
    "photos",
    "nationalPhoneNumber",
    "internationalPhoneNumber",
    "websiteUri",
    "googleMapsUri",
    "googleMapsLinks",
    "googleMapsTypeLabel",
    "regularOpeningHours",
    "currentOpeningHours",
    "currentSecondaryOpeningHours",
    "regularSecondaryOpeningHours",
    "addressComponents",
    "adrFormatAddress",
    "plusCode",
    "postalAddress",
    "viewport",
    "attributions",
    "iconMaskBaseUri",
    "iconBackgroundColor",
    "openingDate",
    "utcOffsetMinutes",
    "timeZone",
    "pureServiceAreaBusiness",
    "movedPlace",
    "movedPlaceId",
    "consumerAlert",
    "accessibilityOptions",
    "addressDescriptor",
)

#: Enterprise + Atmosphere Place Details paths (all modelled fields).
DETAILS_ATMOSPHERE_FIELDS: Tuple[str, ...] = (
    "id",
    "name",
    "displayName",
    "formattedAddress",
    "shortFormattedAddress",
    "location",
    "rating",
    "userRatingCount",
    "types",
    "primaryType",
    "priceLevel",
    "businessStatus",
    "photos",
    "nationalPhoneNumber",
    "internationalPhoneNumber",
    "websiteUri",
    "googleMapsUri",
    "regularOpeningHours",
    "currentOpeningHours",
    "currentSecondaryOpeningHours",
    "regularSecondaryOpeningHours",
    "addressComponents",
    "adrFormatAddress",
    "plusCode",
    "postalAddress",
    "primaryTypeDisplayName",
    "viewport",
    "attributions",
    "googleMapsTypeLabel",
    "editorialSummary",
    "iconMaskBaseUri",
    "iconBackgroundColor",
    "openingDate",
    "utcOffsetMinutes",
    "pureServiceAreaBusiness",
    "movedPlace",
    "movedPlaceId",
    "reviews",
    "takeout",
    "delivery",
    "dineIn",
    "curbsidePickup",
    "reservable",
    "servesBreakfast",
    "servesLunch",
    "servesDinner",
    "servesBeer",
    "servesWine",
    "servesBrunch",
    "servesVegetarianFood",
    "outdoorSeating",
    "liveMusic",
    "menuForChildren",
    "servesCocktails",
    "servesDessert",
    "servesCoffee",
    "goodForChildren",
    "allowsDogs",
    "restroom",
    "goodForGroups",
    "goodForWatchingSports",
    "paymentOptions",
    "parkingOptions",
    "accessibilityOptions",
    "timeZone",
    "generativeSummary",
    "reviewSummary",
    "consumerAlert",
    "googleMapsLinks",
    "priceRange",
    "evChargeOptions",
    "addressDescriptor",
)

#: One segment of a field path. Wire field names are camelCase
#: identifiers of at least two characters; the two character floor is
#: what keeps a shredded one-character path out even when a caller
#: materializes a string into a list themselves.
_SEGMENT = re.compile(r"[A-Za-z][A-Za-z0-9]+")


def _set_sort_key(value: Any) -> tuple[int, str]:
    """A sort key for set members that cannot raise."""
    if isinstance(value, str):
        return (0, value)
    return (1, _safe_repr(value))


@dataclass(frozen=True, slots=True)
class FieldMask:
    """An immutable, validated set of field paths for one request.

    >>> mask = FieldMask("places.displayName", "places.rating")
    >>> mask.header_value
    'places.displayName,places.rating'
    """

    paths: Tuple[str, ...]

    def __init__(self, *paths: str) -> None:
        if not paths:
            raise ConfigError(
                "FieldMask requires at least one field path",
                context="FieldMask",
            )
        if len(paths) > MAX_MATERIALIZED_ITEMS:
            raise ConfigError(
                f"FieldMask takes at most {MAX_MATERIALIZED_ITEMS} "
                f"field paths, got {len(paths)}",
                context="FieldMask",
            )
        encoded = []
        pending: list[tuple[int, bytes]] = []

        def flush_pending() -> None:
            if not pending:
                return
            bad = _placekit.mask_first_invalid_path(
                [data for _index, data in pending]
            )
            if bad is not None:
                index = pending[bad][0]
                raise ConfigError(
                    f"invalid field mask path: {_safe_repr(paths[index])}",
                    context="FieldMask",
                )
            pending.clear()

        for index, path in enumerate(paths):
            if type(path) is not str:
                flush_pending()
            if not isinstance(path, str):
                raise ConfigError(
                    f"invalid field mask path: {_safe_repr(path)}",
                    context="FieldMask",
                )
            if type(path) is not str:
                try:
                    _valid_path(path)
                except Exception as exc:
                    raise ConfigError(
                        f"invalid field mask path: {_safe_repr(path)}",
                        context="FieldMask",
                    ) from exc
            data = _encode_path(path)
            if type(path) is str:
                pending.append((index, data))
            elif not _placekit.mask_valid_path(data):
                raise ConfigError(
                    f"invalid field mask path: {_safe_repr(path)}",
                    context="FieldMask",
                )
            encoded.append(data)
        flush_pending()
        try:
            dict.fromkeys(paths)
        except Exception as exc:
            raise ConfigError(
                "a field mask path raised while its duplicates "
                "were being dropped",
                context="FieldMask",
            ) from exc
        unique = tuple(
            paths[index] for index in _placekit.mask_unique_indices(encoded)
        )
        object.__setattr__(self, "paths", unique)

    @property
    def header_value(self) -> str:
        """The value sent in the X-Goog-FieldMask header."""
        return ",".join(self.paths)

    @property
    def billing_tier(self) -> str:
        """The Google Places API (New) SKU billing tier for this mask."""
        return mask_tier(self)

    def with_fields(self, *paths: str) -> "FieldMask":
        """Return a new FieldMask combining this mask with additional paths."""
        if not paths:
            return self
        return FieldMask(*self.paths, *paths)

    def without_fields(self, *paths: str) -> "FieldMask":
        """Return a new FieldMask with the given paths removed."""
        if not paths:
            return self
        for path in paths:
            if not isinstance(path, str):
                raise ConfigError(
                    f"invalid field mask path: {_safe_repr(path)}",
                    context="FieldMask",
                )
        drop = set(paths)
        remaining = [p for p in self.paths if p not in drop]
        if not remaining:
            raise ConfigError(
                "FieldMask requires at least one field path",
                context="FieldMask",
            )
        return FieldMask(*remaining)

    def __or__(self, other: object) -> "FieldMask":
        if isinstance(other, FieldMask):
            return FieldMask(*self.paths, *other.paths)
        return NotImplemented

    @classmethod
    def of(cls, paths: "FieldMask | Iterable[str]") -> "FieldMask":
        """Build a mask from any iterable of paths."""
        if isinstance(paths, FieldMask):
            return paths
        if isinstance(paths, (str, bytes)):
            raise ConfigError(
                "FieldMask.of expects an iterable of field paths, "
                f"not a single string: {_safe_repr(paths)}",
                context="FieldMask",
            )
        from_set = isinstance(paths, (set, frozenset))
        try:
            items = _materialize_bounded(
                "field paths", paths, MAX_MATERIALIZED_ITEMS
            )
        except ConfigError as exc:
            if exc.context is None:
                exc.context = "FieldMask"
            raise
        if from_set:
            try:
                keys = [_set_sort_key(item) for item in items]
                sorted(range(len(items)), key=keys.__getitem__)
            except Exception as exc:
                raise ConfigError(
                    "a field mask path raised while the set of "
                    "paths was being sorted",
                    context="FieldMask",
                ) from exc
            order = _placekit.mask_sorted_order(
                [(rank, _encode_path(text)) for rank, text in keys]
            )
            items = [items[index] for index in order]
        return cls(*items)

    @classmethod
    def text_search(cls) -> "FieldMask":
        """The default Text Search mask (IDs Only)."""
        return cls.search_ids_only() if cls is FieldMask else cls(*TEXT_SEARCH_FIELDS)

    @classmethod
    def nearby_search(cls) -> "FieldMask":
        """The default Nearby Search mask."""
        if cls is FieldMask:
            return _curated_default("nearby_search", NEARBY_SEARCH_FIELDS)
        return cls(*NEARBY_SEARCH_FIELDS)

    @classmethod
    def place_details(cls) -> "FieldMask":
        """The default Place Details mask (IDs Only)."""
        return cls.details_ids_only() if cls is FieldMask else cls(*PLACE_DETAILS_FIELDS)

    @classmethod
    def search_ids_only(cls) -> "FieldMask":
        """Text Search IDs Only preset."""
        if cls is FieldMask:
            return _curated_default("search_ids_only", SEARCH_IDS_ONLY_FIELDS)
        return cls(*SEARCH_IDS_ONLY_FIELDS)

    @classmethod
    def search_essentials(cls) -> "FieldMask":
        """Search Essentials preset (identity + address/location)."""
        if cls is FieldMask:
            return _curated_default("search_essentials", SEARCH_ESSENTIALS_FIELDS)
        return cls(*SEARCH_ESSENTIALS_FIELDS)

    @classmethod
    def search_pro(cls) -> "FieldMask":
        """Search Pro tier preset."""
        if cls is FieldMask:
            return _curated_default("search_pro", SEARCH_PRO_FIELDS)
        return cls(*SEARCH_PRO_FIELDS)

    @classmethod
    def search_enterprise(cls) -> "FieldMask":
        """Search Enterprise tier preset."""
        if cls is FieldMask:
            return _curated_default("search_enterprise", SEARCH_ENTERPRISE_FIELDS)
        return cls(*SEARCH_ENTERPRISE_FIELDS)

    @classmethod
    def search_atmosphere(cls) -> "FieldMask":
        """Search Enterprise + Atmosphere tier preset."""
        if cls is FieldMask:
            return _curated_default("search_atmosphere", SEARCH_ATMOSPHERE_FIELDS)
        return cls(*SEARCH_ATMOSPHERE_FIELDS)

    @classmethod
    def details_ids_only(cls) -> "FieldMask":
        """Place Details IDs Only preset."""
        if cls is FieldMask:
            return _curated_default("details_ids_only", DETAILS_IDS_ONLY_FIELDS)
        return cls(*DETAILS_IDS_ONLY_FIELDS)

    @classmethod
    def details_essentials(cls) -> "FieldMask":
        """Place Details Essentials preset."""
        if cls is FieldMask:
            return _curated_default("details_essentials", DETAILS_ESSENTIALS_FIELDS)
        return cls(*DETAILS_ESSENTIALS_FIELDS)

    @classmethod
    def details_pro(cls) -> "FieldMask":
        """Place Details Pro tier preset."""
        if cls is FieldMask:
            return _curated_default("details_pro", DETAILS_PRO_FIELDS)
        return cls(*DETAILS_PRO_FIELDS)

    @classmethod
    def details_enterprise(cls) -> "FieldMask":
        """Place Details Enterprise tier preset."""
        if cls is FieldMask:
            return _curated_default("details_enterprise", DETAILS_ENTERPRISE_FIELDS)
        return cls(*DETAILS_ENTERPRISE_FIELDS)

    @classmethod
    def details_atmosphere(cls) -> "FieldMask":
        """Place Details Enterprise + Atmosphere tier preset (all modelled fields)."""
        if cls is FieldMask:
            return _curated_default("details_atmosphere", DETAILS_ATMOSPHERE_FIELDS)
        return cls(*DETAILS_ATMOSPHERE_FIELDS)


_CURATED_DEFAULTS: dict[str, "FieldMask"] = {}


def _curated_default(name: str, fields: Tuple[str, ...]) -> "FieldMask":
    mask = _CURATED_DEFAULTS.get(name)
    if mask is None:
        mask = FieldMask(*fields)
        _CURATED_DEFAULTS[name] = mask
    return mask


#: Accepted shapes for the ``fields`` argument of client methods.
FieldsLike = Union[FieldMask, Iterable[str], None]


def _encode_path(path: str) -> bytes:
    """The byte form of one path for the core crossing."""
    return str.encode(path, "utf-8", "surrogatepass")


def _valid_path(path: str) -> bool:
    """Whether one path matches the wire grammar."""
    if not path or path.strip() != path or "," in path:
        return False
    return all(_SEGMENT.fullmatch(segment) for segment in path.split("."))


def _mask_paths(mask: FieldMask) -> list[str]:
    """The paths of a mask instance, read defensively."""
    try:
        paths = mask.paths
    except Exception as exc:
        raise ConfigError(
            "the FieldMask carries no readable paths",
            context="FieldMask",
        ) from exc
    if isinstance(paths, (str, bytes)) or not isinstance(paths, (tuple, list)):
        raise ConfigError(
            "the FieldMask paths must be a tuple of strings, "
            f"got {_safe_repr(paths)}",
            context="FieldMask",
        )
    try:
        items = _materialize_bounded(
            "field paths", paths, MAX_MATERIALIZED_ITEMS
        )
    except ConfigError as exc:
        if exc.context is None:
            exc.context = "FieldMask"
        raise
    for item in items:
        if not isinstance(item, str):
            raise ConfigError(
                f"invalid field mask path: {_safe_repr(item)}",
                context="FieldMask",
            )
    return items


def normalize_fields(fields: FieldsLike) -> list[str] | None:
    """Normalize a fields argument into a plain list of paths, or None."""
    if fields is None:
        return None
    if isinstance(fields, FieldMask):
        return _mask_paths(fields)
    if isinstance(fields, (str, bytes)):
        raise ConfigError(
            "fields must be an iterable of field paths or a FieldMask, "
            f"not a single string: {_safe_repr(fields)}",
            context="FieldMask",
        )
    return list(FieldMask.of(fields).paths)


def mask_tier(
    fields: FieldsLike, *, endpoint: Optional[str] = None
) -> str:
    """Return the Google Places API (New) billing SKU tier for ``fields``.

    Returns one of ``"ids_only"``, ``"essentials"``, ``"pro"``,
    ``"enterprise"``, ``"enterprise_atmosphere"``, or ``"unknown"``.
    When ``fields`` is ``None`` and ``endpoint`` is specified, returns the
    tier of that endpoint's default mask (for ``autocomplete``, ``"essentials"``
    for the default field set).
    """
    if endpoint is not None and not isinstance(endpoint, str):
        raise ConfigError(
            f"endpoint must be a string, got {_safe_repr(endpoint)}",
            context="mask_tier",
        )
    if fields is None:
        if endpoint is None or endpoint == "place_details":
            paths = list(PLACE_DETAILS_FIELDS)
        elif endpoint == "text_search":
            paths = list(TEXT_SEARCH_FIELDS)
        elif endpoint == "nearby_search":
            paths = list(NEARBY_SEARCH_FIELDS)
        elif endpoint == "autocomplete":
            return "essentials"
        else:
            raise ConfigError(
                f"unknown endpoint for mask_tier: {_safe_repr(endpoint)}",
                context="mask_tier",
            )
    else:
        normalized = normalize_fields(fields)
        assert normalized is not None
        paths = normalized
    encoded = [_encode_path(p) for p in paths]
    try:
        return _placekit.mask_tier(encoded, endpoint)
    except ValueError as exc:
        raise ConfigError(str(exc), context="mask_tier") from exc


__all__ = [
    "DETAILS_ATMOSPHERE_FIELDS",
    "DETAILS_ENTERPRISE_FIELDS",
    "DETAILS_ESSENTIALS_FIELDS",
    "DETAILS_IDS_ONLY_FIELDS",
    "DETAILS_PRO_FIELDS",
    "MAX_MATERIALIZED_ITEMS",
    "NEARBY_SEARCH_FIELDS",
    "PLACE_DETAILS_FIELDS",
    "SEARCH_ATMOSPHERE_FIELDS",
    "SEARCH_ENTERPRISE_FIELDS",
    "SEARCH_ESSENTIALS_FIELDS",
    "SEARCH_IDS_ONLY_FIELDS",
    "SEARCH_PRO_FIELDS",
    "TEXT_SEARCH_FIELDS",
    "FieldMask",
    "FieldsLike",
    "mask_tier",
    "normalize_fields",
]
