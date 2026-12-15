import datetime
from typing import cast

import strawberry
from kante.types import Info

from facade import models, types
from facade.models.booking import overlapping
from facade.types.base import build_prescoped_queryset


def bookings(
    info: Info,
    start: datetime.datetime,
    end: datetime.datetime,
    identifier: str | None = None,
    object: strawberry.ID | None = None,
) -> list[types.Booking]:
    """The bookings that take any of ``[start, end)``, earliest first: of one thing, or of all."""
    if end <= start:
        raise ValueError("end must be after start")
    queryset = build_prescoped_queryset(
        info, models.Booking.objects.select_related("task"), field="organization"
    )
    if identifier is not None:
        queryset = queryset.filter(identifier=identifier)
    if object is not None:
        queryset = queryset.filter(object=str(object))
    return cast(
        "list[types.Booking]",
        list(overlapping(queryset, start, end).order_by("span_start", "id")),
    )
