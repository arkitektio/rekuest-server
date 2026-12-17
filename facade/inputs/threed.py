"""Inputs for keeping where agents stand in a space (a room)."""

import strawberry
from pydantic import BaseModel, Field
from strawberry.experimental import pydantic


class SavePlacementInputModel(BaseModel):
    room: str = Field(
        description="The space's reference: a blok's `room` (a URI such as `room:helsinki-lab`, or `app/<identifier>/<key>`). The space is made when none has it yet."
    )
    agent: str = Field(description="The agent whose pose is kept.")
    role: str = Field(description="The dependency key it was placed under (`robot`).")
    affine_matrix: list[list[float]] = Field(
        description="Where it stands: a 4x4 affine matrix, row-major, in meters with Y up, from the agent's model into the space."
    )
    slot: str | None = Field(
        default=None,
        description="The slot it sits in (of an agent or thing standing in the room): the pose is then from the slot's origin.",
    )
    on: str | None = Field(
        default=None,
        description="A thing with dynamic slots it is put down on: a slot is made where it lands, the pose relative to that thing.",
    )


@pydantic.input(
    SavePlacementInputModel,
    description="Keep where an agent stands in a space, for everyone.",
)
class SavePlacementInput:
    room: str
    agent: strawberry.ID
    role: str
    affine_matrix: list[list[float]] = strawberry.field(
        description="Where it stands: a 4x4 affine matrix, row-major, in meters with Y up; in the room, or from its slot's origin when `slot` is given."
    )
    slot: strawberry.ID | None = strawberry.field(
        default=None,
        description="The slot it sits in, of an agent or thing standing in the room: one occupant each, and what does not fit is refused. Left out (and `on` too), it stands in the room itself (a frame, a bench), out of any slot.",
    )
    on: strawberry.ID | None = strawberry.field(
        default=None,
        description="A thing with dynamic slots (a bench top, a box) it is put down on, anywhere: a slot is made where it lands (or its slot there moved), `affineMatrix` relative to that thing. Not with `slot`.",
    )


class SetRangeInputModel(BaseModel):
    agent: str = Field(description="The movable agent, placed in a room.")
    extent: list[float] | None = Field(
        default=None,
        min_length=3,
        max_length=3,
        description="[x, y, z] in meters: the box its body stays in, centred on its origin and rising from it. Null: back to what its app declared.",
    )
    affine_matrix: list[list[float]] | None = Field(
        default=None,
        description="Where the box's origin is in the agent's frame: a 4x4, row-major, meters, Y up. Null: the frame's origin.",
    )


@pydantic.input(
    SetRangeInputModel,
    description="Say where a movable agent's body may go from where it is placed.",
)
class SetRangeInput:
    agent: strawberry.ID
    extent: list[float] | None = strawberry.field(
        default=None,
        description="[x, y, z] in meters: the box its body stays in, centred on its origin and rising from it. Null: back to what its app declared.",
    )
    affine_matrix: list[list[float]] | None = strawberry.field(
        default=None,
        description="Where the box's origin is in the agent's frame: a 4x4, row-major, meters, Y up. Null: the frame's origin.",
    )


class CreateSpaceInputModel(BaseModel):
    name: str = Field(
        min_length=1, description="What the lab calls the room ('Lab 2.14')."
    )
    description: str | None = None
    reference: str | None = Field(
        default=None,
        description="What finds it again: a blok's `room` (`room:lab-214`). Left out, made from the name.",
    )


@pydantic.input(
    CreateSpaceInputModel,
    description="A new room of the organization, empty until something is placed in it.",
)
class CreateSpaceInput:
    name: str
    description: str | None = None
    reference: str | None = strawberry.field(
        default=None,
        description="What finds it again: a blok's `room` (`room:lab-214`). Left out, made from the name.",
    )


class ResetPlacementInputModel(BaseModel):
    room: str = Field(description="The space's reference.")
    agent: str = Field(description="The agent whose kept pose is forgotten.")


@pydantic.input(
    ResetPlacementInputModel,
    description="Forget where an agent was left in a space, so the blok that places it decides again.",
)
class ResetPlacementInput:
    room: str
    agent: strawberry.ID
