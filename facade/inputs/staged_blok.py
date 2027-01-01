"""Inputs of staged bloks: drafts with one picture."""

from __future__ import annotations

import strawberry
from pydantic import BaseModel, Field
from strawberry.experimental import pydantic

from facade.json_types import JSONObject
from rekuest_core import scalars as rscalars


class StageBlokInputModel(BaseModel):
    """A draft and what it looks like."""

    name: str = Field(
        min_length=1,
        max_length=200,
        description="What the draft is called. Staging under a name again replaces the caller's draft of that name, its picture included.",
    )
    source: str = Field(
        max_length=200_000,
        description="The draft as BSX. It is kept as it is: one that would not save can be staged too.",
    )
    preview: str = Field(
        description="The media store holding its picture, uploaded by the caller for this draft."
    )
    demo: JSONObject | None = Field(
        default=None, description="The sample values it was drawn with."
    )
    width: int | None = Field(
        default=None, gt=0, description="The width it was drawn at, in CSS pixels."
    )


@pydantic.input(StageBlokInputModel, description="A draft of a blok and its picture.")
class StageBlokInput:
    name: str
    source: str
    preview: strawberry.ID
    demo: rscalars.AnyDefault | None = None
    width: int | None = None


@strawberry.input(description="Input for deleting a staged blok.")
class DeleteStagedBlokInput:
    id: strawberry.ID
