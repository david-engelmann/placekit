from dataclasses import dataclass
from typing import Iterable, Optional, Tuple, Union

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

MAX_MATERIALIZED_ITEMS: int

TEXT_SEARCH_FIELDS: Tuple[str, ...]
NEARBY_SEARCH_FIELDS: Tuple[str, ...]
PLACE_DETAILS_FIELDS: Tuple[str, ...]
SEARCH_IDS_ONLY_FIELDS: Tuple[str, ...]
SEARCH_ESSENTIALS_FIELDS: Tuple[str, ...]
SEARCH_PRO_FIELDS: Tuple[str, ...]
SEARCH_ENTERPRISE_FIELDS: Tuple[str, ...]
SEARCH_ATMOSPHERE_FIELDS: Tuple[str, ...]
DETAILS_IDS_ONLY_FIELDS: Tuple[str, ...]
DETAILS_ESSENTIALS_FIELDS: Tuple[str, ...]
DETAILS_PRO_FIELDS: Tuple[str, ...]
DETAILS_ENTERPRISE_FIELDS: Tuple[str, ...]
DETAILS_ATMOSPHERE_FIELDS: Tuple[str, ...]

@dataclass(frozen=True, slots=True)
class FieldMask:
    paths: Tuple[str, ...]
    def __init__(self, *paths: str) -> None: ...
    @property
    def header_value(self) -> str: ...
    @property
    def billing_tier(self) -> str: ...
    def with_fields(self, *paths: str) -> "FieldMask": ...
    def without_fields(self, *paths: str) -> "FieldMask": ...
    def __or__(self, other: object) -> "FieldMask": ...
    @classmethod
    def of(cls, paths: Iterable[str] | "FieldMask") -> "FieldMask": ...
    @classmethod
    def text_search(cls) -> "FieldMask": ...
    @classmethod
    def nearby_search(cls) -> "FieldMask": ...
    @classmethod
    def place_details(cls) -> "FieldMask": ...
    @classmethod
    def search_ids_only(cls) -> "FieldMask": ...
    @classmethod
    def search_essentials(cls) -> "FieldMask": ...
    @classmethod
    def search_pro(cls) -> "FieldMask": ...
    @classmethod
    def search_enterprise(cls) -> "FieldMask": ...
    @classmethod
    def search_atmosphere(cls) -> "FieldMask": ...
    @classmethod
    def details_ids_only(cls) -> "FieldMask": ...
    @classmethod
    def details_essentials(cls) -> "FieldMask": ...
    @classmethod
    def details_pro(cls) -> "FieldMask": ...
    @classmethod
    def details_enterprise(cls) -> "FieldMask": ...
    @classmethod
    def details_atmosphere(cls) -> "FieldMask": ...

FieldsLike = Union[FieldMask, Iterable[str], None]

def normalize_fields(fields: FieldsLike) -> list[str] | None: ...
def mask_tier(fields: FieldsLike, *, endpoint: Optional[str] = ...) -> str: ...
