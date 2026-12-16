"""Booking profiles and things (RFC-2).

A profile makes an agent bookable: its capacity, hours and closures. A booking is scheduling, not
enforcement. A profile may link what the agent is in another service (``@mikro/setup:12``): an
opaque pointer, never read here. A thing is an agent that never acts (kind ``THING``).
"""

import datetime
import zoneinfo

from authentikate.models import Organization
from django.contrib.auth import get_user_model
from django.db import models
from django.db.models import Q
from django.db.models.functions import Now


class Resource(models.Model):
    """The booking profile of an agent: a vibratome, a bench, a robot, a person."""

    organization_id: int
    agent_id: int

    organization = models.ForeignKey(
        Organization,
        on_delete=models.CASCADE,
        related_name="resources",
        help_text="The organization it is booked in (its agent's)",
    )
    agent = models.OneToOneField(
        "Agent",
        on_delete=models.CASCADE,
        related_name="resource",
        help_text="The agent this profile makes bookable",
    )
    capacity = models.PositiveIntegerField(
        default=1,
        db_default=1,
        help_text="How many tasks may hold it at once (an incubator: 6)",
    )
    link_identifier = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="What it is in its own service (@mikro/setup); never read here",
    )
    link_object = models.CharField(
        max_length=1000, null=True, blank=True, help_text="The id of that object"
    )
    timezone = models.CharField(
        max_length=100,
        default="UTC",
        db_default="UTC",
        help_text="The wall clock its hours are on (IANA name)",
    )
    weekly = models.JSONField(
        null=True,
        blank=True,
        help_text="[{weekday: 0 (Monday) to 6, opens: 'HH:MM', closes: 'HH:MM'}], several a day for a break; a day with none is closed. Null: bookable any time",
    )
    creator = models.ForeignKey(
        get_user_model(),
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        help_text="Who made it",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["organization", "link_identifier", "link_object"],
                condition=Q(link_identifier__isnull=False),
                name="resource_one_per_link",
            ),
            models.CheckConstraint(
                condition=Q(link_identifier__isnull=True, link_object__isnull=True)
                | Q(link_identifier__isnull=False, link_object__isnull=False),
                name="resource_link_whole",
            ),
        ]

    def __str__(self) -> str:
        return f"profile of agent {self.agent_id}"


class Thing(models.Model):
    """What makes an agent of kind ``THING`` a thing: its label and design. Never interpreted."""

    agent_id: int

    agent = models.OneToOneField(
        "Agent",
        on_delete=models.CASCADE,
        related_name="thing",
        help_text="The thing's agent",
    )
    label = models.CharField(
        max_length=200,
        null=True,
        blank=True,
        db_index=True,
        help_text="Free text that filters lists and pickers ('holder', 'vibratome')",
    )
    description = models.TextField(null=True, blank=True)
    model = models.CharField(
        max_length=2000,
        null=True,
        blank=True,
        help_text="How it looks: an asset (a GLB), for pickers and the room view",
    )
    source = models.JSONField(
        null=True,
        blank=True,
        help_text="How to get one: {print: asset} or {vendor, part}",
    )
    footprint = models.JSONField(
        null=True,
        blank=True,
        help_text="[x, y, z] in meters: the box it takes, its origin the base centre. Null: fit unchecked",
    )
    made_from = models.CharField(
        max_length=200,
        null=True,
        blank=True,
        db_index=True,
        help_text="The hash of the design it was made from, if any",
    )
    dynamic_slots = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Things are put down anywhere on it (a bench top, a box): each makes a slot where it lands",
    )
    creator = models.ForeignKey(
        get_user_model(),
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        help_text="Who made it",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())

    def __str__(self) -> str:
        return f"thing {self.agent_id} ({self.label})"


class ResourceBlock(models.Model):
    """A span a resource cannot be booked: closed for repairs or holidays, or its person busy."""

    resource_id: int

    resource = models.ForeignKey(
        Resource,
        on_delete=models.CASCADE,
        related_name="blocks",
        help_text="The resource it closes",
    )
    start = models.DateTimeField()
    end = models.DateTimeField()
    reason = models.TextField(null=True, blank=True, help_text="Why it is closed")
    source = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="Null: made here. Else the busy feed it came from, which replaces it",
    )
    creator = models.ForeignKey(
        get_user_model(),
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        help_text="Who closed it",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())

    class Meta:
        constraints = [
            models.CheckConstraint(
                condition=Q(end__gt=models.F("start")), name="resource_block_forward"
            )
        ]
        indexes = [
            models.Index(
                fields=["resource", "start", "end"], name="resource_block_span_idx"
            )
        ]


def _local(
    zone: zoneinfo.ZoneInfo, day: datetime.date, time: datetime.time
) -> datetime.datetime:
    """A wall-clock time as an instant, as takt maps it: a repeated one is its first, a skipped one
    an hour later."""
    naive = datetime.datetime.combine(day, time)
    at = naive.replace(tzinfo=zone, fold=0)
    if at.astimezone(datetime.UTC).astimezone(zone).replace(tzinfo=None) != naive:
        at = (naive + datetime.timedelta(hours=1)).replace(tzinfo=zone, fold=0)
    return at


def openings(
    resource: Resource, day: datetime.date
) -> list[tuple[datetime.datetime, datetime.datetime]]:
    """The open spans of ``day`` (on the resource's clock), as takt reads them (``bookings.rs``)."""
    zone = zoneinfo.ZoneInfo(resource.timezone or "UTC")
    spans = []
    for opening in resource.weekly or []:
        if opening.get("weekday") != day.weekday():
            continue
        opens = datetime.time.fromisoformat(opening["opens"])
        midnight = opening["closes"] == "24:00"
        closes = (
            datetime.time()
            if midnight
            else datetime.time.fromisoformat(opening["closes"])
        )
        end_day = (
            day + datetime.timedelta(days=1) if midnight or closes <= opens else day
        )
        spans.append((_local(zone, day, opens), _local(zone, end_day, closes)))
    return spans


def inside_hours(
    resource: Resource, start: datetime.datetime, end: datetime.datetime
) -> bool:
    """Whether ``[start, end)`` falls inside one opening. Always, when it has no hours."""
    if resource.weekly is None:
        return True
    day = start.astimezone(zoneinfo.ZoneInfo(resource.timezone or "UTC")).date()
    return any(
        open_ <= start and close >= end
        for d in (day - datetime.timedelta(days=1), day)
        for open_, close in openings(resource, d)
    )


def peak(spans: list[tuple[datetime.datetime, datetime.datetime]]) -> int:
    """The most spans at once."""
    events = sorted([(s, 1) for s, _ in spans] + [(e, -1) for _, e in spans])
    now = most = 0
    for _, delta in events:
        now += delta
        most = max(most, now)
    return most
