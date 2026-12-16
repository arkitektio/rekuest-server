import builtins
import datetime
from typing import TYPE_CHECKING, Annotated, cast

import strawberry
import strawberry_django
from django.db.models import Q, QuerySet
from kante.types import Info

from facade import models
from facade.models.booking import overlapping, with_span
from facade.models.resource import inside_hours, peak
from facade.types.base import build_prescoped_queryset
from facade.types.resource import ResourceBlock

if TYPE_CHECKING:
    from facade.types.resource import Resource
    from facade.types.task import Task


def _same_thing(booking: models.Booking) -> QuerySet[models.Booking]:
    """The organization's other bookings of what ``booking`` books: its resource, or its pair."""
    same = Q(identifier=booking.identifier, object=booking.object)
    if booking.resource_id is not None:
        same |= Q(resource_id=booking.resource_id)
    return models.Booking.objects.filter(
        same, organization_id=booking.organization_id
    ).exclude(pk=booking.pk)


def _span(booking: models.Booking) -> tuple[datetime.datetime, datetime.datetime]:
    """Its times: annotated by the query, else read off one row."""
    start = getattr(booking, "span_start", None)
    end = getattr(booking, "span_end", None)
    if start is None or end is None:
        row = with_span(models.Booking.objects.filter(pk=booking.pk)).get()
        start, end = row.span_start, row.span_end  # pyright: ignore[reportAttributeAccessIssue]  annotations
    return start, end


@strawberry_django.type(
    models.Booking,
    description="A thing (e.g. a setup) a task occupies for its time: scheduling, not enforcement. Its times are its task's.",
)
class Booking:
    id: strawberry.ID
    identifier: str = strawberry.field(
        description="The thing's structure identifier, e.g. @mikro/setup"
    )
    object: str = strawberry.field(description="The thing's id within its structure")
    task: Annotated["Task", strawberry.lazy("facade.types.task")] = strawberry.field(
        description="The task that occupies it."
    )
    resource: Annotated["Resource", strawberry.lazy("facade.types.resource")] | None = (
        strawberry.field(description="The booking profile booked, when one is it.")
    )
    answer: str | None = strawberry.field(
        description="A person's answer: REQUESTED, ACCEPTED or DECLINED; null for things. Advisory, never a gate."
    )
    answer_reason: str | None = strawberry.field(description="Why, when they declined.")
    answered_at: datetime.datetime | None
    must_confirm: bool = strawberry.field(
        description="The task is held at its time unless this person accepted."
    )

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.Booking], info: Info, **kwargs: builtins.object
    ) -> QuerySet[models.Booking]:
        return build_prescoped_queryset(info, queryset, field="organization")

    @strawberry_django.field(
        description="When it starts: its task's notBefore, else its dispatch, else its creation."
    )
    def start(self) -> datetime.datetime:
        return _span(cast("models.Booking", self))[0]

    @strawberry_django.field(
        description="When it ends: its task's end, else the later of now and start + duration (an hour when none)."
    )
    def end(self) -> datetime.datetime:
        return _span(cast("models.Booking", self))[1]

    @strawberry_django.field(
        description="Other bookings of the same thing (its resource, or the same identifier and object) that overlap this one; overbooked says whether that is more than it holds."
    )
    def clashes(self, info: Info) -> list["Booking"]:
        booking = cast("models.Booking", self)
        start, end = _span(booking)
        return cast(
            "list[Booking]", list(overlapping(_same_thing(booking), start, end))
        )

    @strawberry_django.field(
        description="Whether more bookings than its resource's capacity (one, without a resource) hold it at once, this one included."
    )
    def overbooked(self, info: Info) -> bool:
        booking = cast("models.Booking", self)
        start, end = _span(booking)
        others = list(overlapping(_same_thing(booking), start, end))
        if booking.resource is not None:
            # Its agent's own planned or started work takes it too (takt: `OWN_WORK`).
            own = models.Task.objects.filter(agent_id=booking.resource.agent_id).filter(
                Q(not_before__isnull=False) | Q(picked_up_at__isnull=False)
            )
            others += list(
                overlapping(own.exclude(pk=booking.task_id), start, end, task="")
            )
        spans = [
            (max(o.span_start, start), min(o.span_end, end))  # pyright: ignore[reportAttributeAccessIssue]  annotations
            for o in others
        ]
        capacity = booking.resource.capacity if booking.resource else 1
        return peak(spans) + 1 > capacity

    @strawberry_django.field(
        description="Whether it falls outside its resource's opening hours. False without a resource."
    )
    def outside_hours(self, info: Info) -> bool:
        booking = cast("models.Booking", self)
        if booking.resource is None:
            return False
        start, end = _span(booking)
        return not inside_hours(booking.resource, start, end)

    @strawberry_django.field(
        description="When its resource is closed during it (repairs, holidays, its person busy)."
    )
    def blocked_by(self, info: Info) -> list[ResourceBlock]:
        booking = cast("models.Booking", self)
        if booking.resource_id is None:
            return []
        start, end = _span(booking)
        return cast(
            "list[ResourceBlock]",
            list(
                models.ResourceBlock.objects.filter(
                    resource_id=booking.resource_id, start__lt=end, end__gt=start
                ).order_by("start")
            ),
        )
