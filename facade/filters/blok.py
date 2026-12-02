# pyright: reportExplicitAny=false
# strawberry-django's `auto` (a field whose type comes from the model) is itself spelled `Any`.
"""Filters and orders for bloks and materialized bloks."""

from __future__ import annotations

import strawberry
import strawberry_django
from django.db.models import Q, QuerySet
from django.db.models.expressions import RawSQL
from strawberry import auto
from strawberry.types import Info
from strawberry_django.fields.filter_order import filter_field

from facade import inputs, managers, models
from facade.filters.action import any_port_demands
from rekuest_core import enums as renums


def _bloks_for_demands(info: Info, value: list[inputs.PortDemandInput]) -> RawSQL:
    """The ids of the bloks whose args accept what ``value`` demands (``requires`` included)."""
    return managers.get_port_demand_subquery(
        [managers.PortDemand.of(demand) for demand in value],
        organization_id=info.context.request.organization.id,
        owner="blok",
    )


@strawberry_django.order_type(models.MaterializedBlok)
class MaterializedBlokOrder:
    created_at: auto


@strawberry_django.filter_type(models.Blok, description="A way to filter bloks")
class BlokFilter:
    @filter_field(
        description="Only bloks an app provides (true) or only custom bloks users made (false)."
    )
    def provided(
        self, info: Info, queryset: QuerySet[models.Blok], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Blok], Q]:
        return queryset.filter(**{f"{prefix}app__isnull": not value}), Q()

    @filter_field(
        description="Search by name or description (case-insensitive substring)."
    )
    def search(
        self,
        info: Info,
        queryset: QuerySet[models.Blok],
        value: str | None,
        prefix: str,
    ) -> tuple[QuerySet[models.Blok], Q]:
        if not value:
            return queryset, Q()
        return queryset.filter(
            Q(**{f"{prefix}name__icontains": value})
            | Q(**{f"{prefix}description__icontains": value})
        ), Q()

    @filter_field(
        description="Only bloks whose name starts with this (case-insensitive): the names a new blok would collide with, e.g. `X panel` and `X panel 2` for `X panel`."
    )
    def name_starts_with(
        self, info: Info, queryset: QuerySet[models.Blok], value: str, prefix: str
    ) -> tuple[QuerySet[models.Blok], Q]:
        return queryset.filter(**{f"{prefix}name__istartswith": value}), Q()

    @filter_field(
        description="Only bloks that render in one of these contexts: PANEL and SCENE are interfaces to open, LOGO draws an agent or an action."
    )
    def contexts(
        self,
        info: Info,
        queryset: QuerySet[models.Blok],
        value: list[renums.ComponentContext],
        prefix: str,
    ) -> tuple[QuerySet[models.Blok], Q]:
        return queryset.filter(
            **{f"{prefix}context__in": [context.value for context in value]}
        ), Q()

    @filter_field(description="Only bloks the caller pinned (true) or did not (false).")
    def pinned(
        self, info: Info, queryset: QuerySet[models.Blok], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Blok], Q]:
        return queryset, Q(
            **{f"{prefix}pinned_by__id": info.context.request.user.id}
        ) if value else ~Q(**{f"{prefix}pinned_by__id": info.context.request.user.id})

    @filter_field(
        description="Only bloks installed from an origin (true) or only ones made here (false)."
    )
    def has_origin(
        self, info: Info, queryset: QuerySet[models.Blok], value: bool, prefix: str
    ) -> tuple[QuerySet[models.Blok], Q]:
        return queryset.filter(**{f"{prefix}origin__isnull": not value}), Q()

    @filter_field(description="Only bloks installed from one of these origins.")
    def origins(
        self, info: Info, queryset: QuerySet[models.Blok], value: list[str], prefix: str
    ) -> tuple[QuerySet[models.Blok], Q]:
        return queryset.filter(**{f"{prefix}origin__in": value}), Q()

    @filter_field(
        description="Only bloks whose args accept these demands: the bloks an item opens in. Same matching as `ActionFilter.demands`, so a match's `descriptors` are checked against each arg's `requires`. Only `ARGS` demands; a blok without args matches none."
    )
    def demands(
        self,
        info: Info,
        queryset: QuerySet[models.Blok],
        value: list[inputs.PortDemandInput],
        prefix: str,
    ) -> tuple[QuerySet[models.Blok], Q]:
        if len(value) == 0:
            return queryset, Q()
        return queryset, Q(**{f"{prefix}id__in": _bloks_for_demands(info, value)})

    @filter_field(
        description="Only bloks whose args accept at least one of these demand sets (each set as `demands`). One statement, so prefer it to `OR`-ing `demands`. An empty list is ignored; an empty set is an error."
    )
    def any_demands(
        self,
        info: Info,
        queryset: QuerySet[models.Blok],
        value: list[list[inputs.PortDemandInput]],
        prefix: str,
    ) -> tuple[QuerySet[models.Blok], Q]:
        return queryset, any_port_demands(info, value, "blok", f"{prefix}id")


@strawberry_django.filter_type(
    models.MaterializedBlok,
    description="A way to filter placements (space memberships)",
)
class MaterializedBlokFilter:
    @filter_field(description="Filter by IDs")
    def ids(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: list[strawberry.ID],
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        return queryset.filter(**{f"{prefix}id__in": value}), Q()

    @filter_field(description="Filter by agent")
    def agent(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        return queryset.filter(**{f"{prefix}agent_mappings__agent_id": value}), Q()

    @filter_field(
        description="Only the bloks this agent brings: its own materializations of what its app provides, whether or not they read the agent."
    )
    def declared_by(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: strawberry.ID,
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        return queryset.filter(**{f"{prefix}declared_by_id": value}), Q()

    @filter_field(
        description="Only agents' own materializations of the bloks they provide (true) or only ones users made (false)."
    )
    def provided(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: bool,
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        return queryset.filter(**{f"{prefix}declared_by__isnull": not value}), Q()

    @filter_field(description="Search by name")
    def search(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: str | None,
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        return queryset.filter(**{f"{prefix}name__icontains": value}), Q()

    @filter_field(
        description="Only materializations of the blok with exactly this name (case-sensitive), unlike the substring `search`."
    )
    def blok_name(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: str,
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        return queryset.filter(**{f"{prefix}blok__name": value}), Q()

    @filter_field(
        description="Only materializations the caller pinned (true) or did not (false)."
    )
    def pinned(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: bool,
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        return queryset, Q(
            **{f"{prefix}pinned_by__id": info.context.request.user.id}
        ) if value else ~Q(**{f"{prefix}pinned_by__id": info.context.request.user.id})

    @filter_field(
        description="Only bloks that render in one of these contexts: PANEL and SCENE are interfaces to open, LOGO draws an agent or an action."
    )
    def contexts(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: list[renums.ComponentContext],
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        """Keep the materialized bloks whose blok renders in one of ``value``."""
        return queryset.filter(
            **{f"{prefix}blok__context__in": [context.value for context in value]}
        ), Q()

    @filter_field(
        description="Only materialized bloks whose blok's args accept these demands: what an item opens in. See `BlokFilter.demands`."
    )
    def demands(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: list[inputs.PortDemandInput],
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        if len(value) == 0:
            return queryset, Q()
        return queryset, Q(**{f"{prefix}blok_id__in": _bloks_for_demands(info, value)})

    @filter_field(
        description="Only materialized bloks whose blok's args accept at least one of these demand sets. See `BlokFilter.anyDemands`."
    )
    def any_demands(
        self,
        info: Info,
        queryset: QuerySet[models.MaterializedBlok],
        value: list[list[inputs.PortDemandInput]],
        prefix: str,
    ) -> tuple[QuerySet[models.MaterializedBlok], Q]:
        return queryset, any_port_demands(info, value, "blok", f"{prefix}blok_id")
