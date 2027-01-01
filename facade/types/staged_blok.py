"""Staged bloks: drafts with one picture."""

from __future__ import annotations

import datetime
from typing import TYPE_CHECKING

import strawberry
import strawberry_django
from arkitekt_datalayer import types as dtypes
from django.db.models import QuerySet
from kante.types import Info

from facade import models
from facade.types.base import build_prescoped_queryset
from rekuest_core import scalars as rscalars

if TYPE_CHECKING:
    # Named in annotations only: strawberry resolves them when it builds the schema.
    from facade.types.auth import User


@strawberry_django.type(
    models.StagedBlok,
    pagination=True,
    description="A draft of a blok, staged to be looked at, and the one picture of it. Staging it again replaces both; nothing of it is a blok until it is created as one.",
)
class StagedBlok:
    id: strawberry.ID
    name: str
    creator: User = strawberry_django.field(description="The user whose draft it is.")
    source: str = strawberry_django.field(
        description="The draft as BSX, kept as sent: it may not check."
    )
    demo: rscalars.AnyDefault = strawberry_django.field(
        description="The sample values it was drawn with."
    )
    width: int | None = strawberry_django.field(
        description="The width it was drawn at, in CSS pixels."
    )
    preview: dtypes.MediaStore = strawberry_django.field(
        description="What it looks like."
    )
    created_at: datetime.datetime
    updated_at: datetime.datetime

    @classmethod
    def get_queryset(
        cls, queryset: QuerySet[models.StagedBlok], info: Info, **kwargs: object
    ) -> QuerySet[models.StagedBlok]:
        return build_prescoped_queryset(info, queryset, field="organization")
