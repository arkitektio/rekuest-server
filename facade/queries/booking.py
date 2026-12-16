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
    resource: strawberry.ID | None = None,
) -> list[types.Booking]:
    """The bookings that take any of ``[start, end)``, earliest first: of one thing or resource, or of all."""
    if end <= start:
        raise ValueError("end must be after start")
    queryset = build_prescoped_queryset(
        info, models.Booking.objects.select_related("task"), field="organization"
    )
    if identifier is not None:
        queryset = queryset.filter(identifier=identifier)
    if object is not None:
        queryset = queryset.filter(object=str(object))
    if resource is not None:
        queryset = queryset.filter(resource_id=resource)
    return cast(
        "list[types.Booking]",
        list(overlapping(queryset, start, end).order_by("span_start", "id")),
    )


def my_bookings(
    info: Info, after: datetime.datetime | None = None, open_only: bool = False
) -> list[types.Booking]:
    """The caller's own bookings as a person, earliest first: what they are needed for."""
    request = info.context.request
    queryset = models.Booking.objects.select_related("task", "resource").filter(
        organization=request.organization,
        resource__agent__kind="HUMAN",
        resource__agent__user=request.user,
    )
    if open_only:
        queryset = queryset.filter(answer="REQUESTED")
    since = after or datetime.datetime.now(datetime.UTC)
    return cast(
        "list[types.Booking]",
        list(
            overlapping(queryset, since, since + datetime.timedelta(days=366)).order_by(
                "span_start", "id"
            )
        ),
    )
