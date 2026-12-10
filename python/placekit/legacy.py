"""Adapters from Google Places API (New) models to legacy response shapes."""

from __future__ import annotations

from html import escape
from typing import Any

from .exceptions import ConfigError
from .models import OpeningHours, OpeningPoint, Place

__all__ = ["to_legacy_details"]

_PRICE_LEVEL_MAP: dict[str, int] = {
    "PRICE_LEVEL_FREE": 0,
    "PRICE_LEVEL_INEXPENSIVE": 1,
    "PRICE_LEVEL_MODERATE": 2,
    "PRICE_LEVEL_EXPENSIVE": 3,
    "PRICE_LEVEL_VERY_EXPENSIVE": 4,
}


def _format_opening_point(point: OpeningPoint) -> dict[str, Any] | None:
    if point.day is None or point.hour is None or point.minute is None:
        return None
    return {
        "day": point.day,
        "time": f"{point.hour:02d}{point.minute:02d}",
    }


def _convert_opening_hours(hours: OpeningHours) -> dict[str, Any]:
    out: dict[str, Any] = {}
    if hours.open_now is not None:
        out["open_now"] = hours.open_now
    if hours.periods:
        periods: list[dict[str, Any]] = []
        for period in hours.periods:
            entry: dict[str, Any] = {}
            if period.open is not None:
                formatted_open = _format_opening_point(period.open)
                if formatted_open is not None:
                    entry["open"] = formatted_open
            if period.close is not None:
                formatted_close = _format_opening_point(period.close)
                if formatted_close is not None:
                    entry["close"] = formatted_close
            if entry:
                periods.append(entry)
        if periods:
            out["periods"] = periods
    if hours.weekday_descriptions:
        out["weekday_text"] = list(hours.weekday_descriptions)
    return out


def to_legacy_details(place: Place) -> dict[str, Any]:
    """Convert a ``Place`` into a legacy Place Details ``result`` dict.

    Maps Google Places API (New) ``Place`` attributes into the field names
    and nested structures historically returned by the legacy Places API
    and ``python-google-places`` clients.
    """
    if not isinstance(place, Place):
        raise ConfigError(
            f"to_legacy_details requires a Place instance, got {type(place).__name__}"
        )

    result: dict[str, Any] = {}
    if place.id:
        result["place_id"] = place.id
    if place.display_text is not None:
        result["name"] = place.display_text
    if place.formatted_address is not None:
        result["formatted_address"] = place.formatted_address
    if place.adr_format_address is not None:
        result["adr_address"] = place.adr_format_address

    if place.address_components:
        result["address_components"] = [
            {
                "long_name": comp.long_text,
                "short_name": comp.short_text,
                "types": list(comp.types),
            }
            for comp in place.address_components
        ]

    geometry: dict[str, Any] = {}
    if place.location is not None:
        geometry["location"] = {
            "lat": place.location.latitude,
            "lng": place.location.longitude,
        }
    if place.viewport is not None:
        geometry["viewport"] = {
            "northeast": {
                "lat": place.viewport.high.latitude,
                "lng": place.viewport.high.longitude,
            },
            "southwest": {
                "lat": place.viewport.low.latitude,
                "lng": place.viewport.low.longitude,
            },
        }
    if geometry:
        result["geometry"] = geometry

    hours = place.opening_hours or place.current_opening_hours
    if hours is not None:
        converted_hours = _convert_opening_hours(hours)
        if converted_hours:
            result["opening_hours"] = converted_hours

    if place.international_phone_number is not None:
        result["international_phone_number"] = place.international_phone_number
    if place.national_phone_number is not None:
        result["formatted_phone_number"] = place.national_phone_number
    if place.website_uri is not None:
        result["website"] = place.website_uri
    if place.google_maps_uri is not None:
        result["url"] = place.google_maps_uri
    if place.rating is not None:
        result["rating"] = place.rating
    if place.user_rating_count is not None:
        result["user_ratings_total"] = place.user_rating_count
    if place.price_level is not None and place.price_level in _PRICE_LEVEL_MAP:
        result["price_level"] = _PRICE_LEVEL_MAP[place.price_level]
    if place.types:
        result["types"] = list(place.types)
    if place.utc_offset_minutes is not None:
        result["utc_offset"] = place.utc_offset_minutes
    if place.business_status is not None:
        result["business_status"] = place.business_status
    if place.icon_mask_base_uri is not None:
        result["icon"] = place.icon_mask_base_uri
    if place.icon_background_color is not None:
        result["icon_background_color"] = place.icon_background_color

    if place.plus_code is not None:
        plus_code: dict[str, Any] = {"global_code": place.plus_code.global_code}
        if place.plus_code.compound_code is not None:
            plus_code["compound_code"] = place.plus_code.compound_code
        result["plus_code"] = plus_code

    if place.photos:
        photos_out: list[dict[str, Any]] = []
        for photo in place.photos:
            attributions = [
                f'<a href="{escape(attr.uri, quote=True)}">{escape(attr.display_name)}</a>'
                if attr.uri
                else escape(attr.display_name)
                for attr in photo.author_attributions
            ]
            photos_out.append(
                {
                    "photo_reference": photo.name,
                    "width": photo.width_px,
                    "height": photo.height_px,
                    "html_attributions": attributions,
                }
            )
        result["photos"] = photos_out

    if place.editorial_summary is not None:
        summary: dict[str, Any] = {"overview": place.editorial_summary.text}
        if place.editorial_summary.language_code is not None:
            summary["language"] = place.editorial_summary.language_code
        result["editorial_summary"] = summary

    return result
