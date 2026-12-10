from typing import Any

from .models import Place

__all__ = ["to_legacy_details"]

def to_legacy_details(place: Place) -> dict[str, Any]: ...
