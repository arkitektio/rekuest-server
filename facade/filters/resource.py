# pyright: reportExplicitAny=false
# strawberry-django's `auto` (a field whose type comes from the model) is itself spelled `Any`.
"""Filters and orders for booking profiles."""

from __future__ import annotations

import strawberry
import strawberry_django
from django.db.models import Q, QuerySet
from strawberry import auto
from strawberry.types import Info
from strawberry_django.fields.filter_order import filter_field

from facade import models


@strawberry_django.order_type(models.Resource)
class ResourceOrder:
    created_at: auto
    capacity: auto


@strawberry_django.filter_type(
    models.Resource, description="A way to filter booking profiles"
)
class ResourceFilter:
    @filter_field(description="Filter by IDs")
    def ids(
        self,
        info: Info,
        queryset: QuerySet[models.Resource],
        value: list[strawberry.ID],
        prefix: str,
    ) -> tuple[QuerySet[models.Resource], Q]:
        return queryset.filter(**{f"{prefix}id__in": value}), Q()

    @filter_field(description="Search its agent's name, or its thing's label")
    def search(
        self,
        info: Info,
        queryset: QuerySet[models.Resource],
        value: str,
        prefix: str,
    ) -> tuple[QuerySet[models.Resource], Q]:
        return queryset, Q(**{f"{prefix}agent__name__icontains": value}) | Q(
            **{f"{prefix}agent__thing__label__icontains": value}
        )

    @filter_field(description="Of agents of these kinds (THING, HUMAN, WEBSOCKET)")
    def agent_kinds(
        self,
        info: Info,
        queryset: QuerySet[models.Resource],
        value: list[str],
        prefix: str,
    ) -> tuple[QuerySet[models.Resource], Q]:
        return queryset.filter(**{f"{prefix}agent__kind__in": value}), Q()

    @filter_field(
        description="The one that links this structure object (@mikro/setup, 12)"
    )
    def linked(
        self,
        info: Info,
        queryset: QuerySet[models.Resource],
        value: list[str],
        prefix: str,
    ) -> tuple[QuerySet[models.Resource], Q]:
        if len(value) != 2:
            raise ValueError("linked is [identifier, object]")
        return queryset.filter(
            **{f"{prefix}link_identifier": value[0], f"{prefix}link_object": value[1]}
        ), Q()

    @filter_field(description="The ones these agents are")
    def agents(
        self,
        info: Info,
        queryset: QuerySet[models.Resource],
        value: list[strawberry.ID],
        prefix: str,
    ) -> tuple[QuerySet[models.Resource], Q]:
        return queryset.filter(**{f"{prefix}agent_id__in": value}), Q()
