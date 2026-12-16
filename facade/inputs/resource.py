"""Inputs for booking profiles, things, slots and people's bookings (RFC-2)."""

import datetime
import re
import zoneinfo

import strawberry
from pydantic import BaseModel, Field, ValidationInfo, field_validator, model_validator
from strawberry.experimental import pydantic

from rekuest_core.inputs.models import AgentSlotInputModel
from rekuest_core.inputs.types import AgentSlotInput

_CLOCK = re.compile(r"^([01]\d|2[0-3]):[0-5]\d$|^24:00$")


class OpeningInputModel(BaseModel):
    weekday: int = Field(ge=0, le=6, description="0 (Monday) to 6 (Sunday)")
    opens: str = Field(description="Local time, HH:MM")
    closes: str = Field(
        description="Local time, HH:MM; 24:00 for midnight, earlier than opens for overnight"
    )

    @field_validator("opens", "closes")
    @classmethod
    def _clock(cls, value: str, info: ValidationInfo) -> str:
        if not _CLOCK.match(value) or (value == "24:00" and info.field_name == "opens"):
            raise ValueError(f"{value!r} is not HH:MM (24:00 only closes)")
        return value


@pydantic.input(OpeningInputModel, description="One opening of a week.")
class OpeningInput:
    weekday: int
    opens: str
    closes: str


def _timezone(value: str | None) -> str | None:
    if value is not None and value not in zoneinfo.available_timezones():
        raise ValueError(f"{value!r} is not an IANA time zone")
    return value


def _link_whole(identifier: str | None, object: str | None) -> None:
    if (identifier is None) != (object is None):
        raise ValueError("A link is an identifier and an object, or neither")
    if identifier is not None and not re.match(r"^@[^/\s]+/[^/\s]+$", identifier):
        raise ValueError(
            f"{identifier!r} is not a structure identifier (@service/name)"
        )


class CreateResourceInputModel(BaseModel):
    agent: str = Field(description="The agent this profile makes bookable")
    capacity: int = Field(
        default=1, ge=1, description="How many tasks may hold it at once"
    )
    link_identifier: str | None = Field(
        default=None, description="What it is in its own service (@mikro/setup)"
    )
    link_object: str | None = Field(default=None, description="That object's id")
    timezone: str = Field(default="UTC", description="The wall clock its hours are on")
    weekly: list[OpeningInputModel] | None = Field(
        default=None, description="When it can be booked; none: any time"
    )

    @field_validator("timezone")
    @classmethod
    def _zone(cls, value: str | None) -> str | None:
        return _timezone(value)

    @model_validator(mode="after")
    def _link(self) -> "CreateResourceInputModel":
        _link_whole(self.link_identifier, self.link_object)
        return self


@pydantic.input(CreateResourceInputModel, description="A booking profile for an agent.")
class CreateResourceInput:
    agent: strawberry.ID
    capacity: int | None = 1
    link_identifier: str | None = None
    link_object: strawberry.ID | None = None
    timezone: str | None = "UTC"
    weekly: list[OpeningInput] | None = None


class UpdateResourceInputModel(BaseModel):
    id: str
    capacity: int | None = Field(default=None, ge=1)
    link_identifier: str | None = None
    link_object: str | None = None
    timezone: str | None = None
    weekly: list[OpeningInputModel] | None = None
    clear: list[str] | None = Field(
        default=None, description="Fields to empty: link, weekly"
    )

    @field_validator("timezone")
    @classmethod
    def _zone(cls, value: str | None) -> str | None:
        return _timezone(value)

    @model_validator(mode="after")
    def _link(self) -> "UpdateResourceInputModel":
        _link_whole(self.link_identifier, self.link_object)
        unknown = set(self.clear or []) - {"link", "weekly"}
        if unknown:
            raise ValueError(f"Cannot clear {sorted(unknown)}")
        return self


@pydantic.input(
    UpdateResourceInputModel,
    description="Change a booking profile: what is given is set, what `clear` names is emptied.",
)
class UpdateResourceInput:
    id: strawberry.ID
    capacity: int | None = None
    link_identifier: str | None = None
    link_object: strawberry.ID | None = None
    timezone: str | None = None
    weekly: list[OpeningInput] | None = None
    clear: list[str] | None = None


class BlockResourceInputModel(BaseModel):
    resource: str
    start: datetime.datetime
    end: datetime.datetime
    reason: str | None = None

    @model_validator(mode="after")
    def _forward(self) -> "BlockResourceInputModel":
        if self.end <= self.start:
            raise ValueError("end must be after start")
        return self


@pydantic.input(
    BlockResourceInputModel,
    description="Close a profile for a span (repairs, holidays).",
)
class BlockResourceInput:
    resource: strawberry.ID
    start: datetime.datetime
    end: datetime.datetime
    reason: str | None = None


class ThingSourceInputModel(BaseModel):
    print: str | None = Field(
        default=None, description="An asset to print it from (an STL)"
    )
    vendor: str | None = None
    part: str | None = Field(default=None, description="The vendor's part number")


@pydantic.input(
    ThingSourceInputModel, description="How to get one: print it, or order it."
)
class ThingSourceInput:
    print: str | None = None
    vendor: str | None = None
    part: str | None = None


class CreateThingInputModel(BaseModel):
    name: str = Field(min_length=1, description="What the lab calls it ('holder 3')")
    label: str | None = Field(
        default=None, description="Free text that filters lists and pickers ('holder')"
    )
    description: str | None = None
    model: str | None = Field(
        default=None, description="How it looks: an asset (a GLB)"
    )
    source: ThingSourceInputModel | None = None
    extent: list[float] | None = Field(default=None, min_length=3, max_length=3)
    footprint: list[float] | None = Field(default=None, min_length=3, max_length=3)
    made_from: str | None = Field(
        default=None,
        description="The design it is made from: a dependency's thing designHash",
    )
    slots: list[AgentSlotInputModel] | None = Field(
        default=None, description="Its slots, posed in its frame: a design's"
    )
    space: str | None = Field(
        default=None,
        description="The room it is in: placed there, where in it not known yet",
    )
    dynamic_slots: bool = Field(
        default=False,
        description="Things are put down anywhere on it (a bench top): each makes a slot where it lands",
    )


@pydantic.input(
    CreateThingInputModel,
    description="A new thing: something physical that never acts, booked and placed like any agent.",
)
class CreateThingInput:
    name: str
    label: str | None = None
    description: str | None = None
    model: str | None = None
    source: ThingSourceInput | None = None
    extent: list[float] | None = strawberry.field(
        default=None,
        description="[x, y, z] in meters: the box it takes, its origin the base centre. Left out, it cannot be placed until it is given one",
    )
    footprint: list[float] | None = strawberry.field(
        default=None,
        description="[x, y, z] in meters: the box it takes",
        deprecation_reason="Give extent.",
    )
    made_from: str | None = strawberry.field(
        default=None,
        description="The design it is made from: a dependency's thing designHash (pass its slots too)",
    )
    slots: list[AgentSlotInput] | None = strawberry.field(
        default=None,
        description="Its slots, posed in its frame: the design's, when made from one",
    )
    space: strawberry.ID | None = strawberry.field(
        default=None,
        description="The room it is in: placed there, where in it not known yet (no pose until someone says)",
    )
    dynamic_slots: bool | None = strawberry.field(
        default=False,
        description="Things are put down anywhere on it (a bench top, a box): each makes a slot where it lands",
    )


class UpdateThingInputModel(BaseModel):
    agent: str
    name: str | None = Field(default=None, min_length=1)
    label: str | None = None
    description: str | None = None
    model: str | None = None
    extent: list[float] | None = Field(default=None, min_length=3, max_length=3)
    footprint: list[float] | None = Field(default=None, min_length=3, max_length=3)
    dynamic_slots: bool | None = None


@pydantic.input(
    UpdateThingInputModel, description="Rename a thing, or change its label."
)
class UpdateThingInput:
    agent: strawberry.ID
    name: str | None = None
    label: str | None = None
    description: str | None = None
    model: str | None = None
    extent: list[float] | None = strawberry.field(
        default=None,
        description="[x, y, z] in meters: its new box, its origin the base centre; all zero takes it away",
    )
    footprint: list[float] | None = strawberry.field(
        default=None, deprecation_reason="Give extent."
    )
    dynamic_slots: bool | None = strawberry.field(
        default=None,
        description="Whether things are put down anywhere on it, each making a slot",
    )


class CreateSlotInputModel(BaseModel):
    thing: str = Field(description="The thing it belongs to (a rack, a bench)")
    name: str = Field(min_length=1, description="'in', '3', 'holder'")
    affine_matrix: list[list[float]] | None = None
    extent: list[float] | None = Field(default=None, min_length=3, max_length=3)
    seat_tolerance: float | None = Field(default=None, ge=0)


@pydantic.input(
    CreateSlotInputModel,
    description="A slot of a thing: one place to put one thing. An app's agents declare their own; a room has none.",
)
class CreateSlotInput:
    thing: strawberry.ID
    name: str
    affine_matrix: list[list[float]] | None = strawberry.field(
        default=None,
        description="Its origin relative to its owner; left out, the owner's",
    )
    extent: list[float] | None = strawberry.field(
        default=None,
        description="[x, y, z] in meters: its box, centred on its origin and rising from it. Null: a point",
    )
    seat_tolerance: float | None = strawberry.field(
        default=None,
        description="Set: a thing seats in it, its width and depth matching the box's within this many meters, no taller. Null: whatever fits in the box",
    )


class FillSlotInputModel(BaseModel):
    slot: str
    label: str = Field(min_length=1)
    note: str | None = None
    task: str | None = None


@pydantic.input(
    FillSlotInputModel,
    description="Fill a slot with something nobody tells apart ('tips'): a label, not a thing.",
)
class FillSlotInput:
    slot: strawberry.ID
    label: str
    note: str | None = None
    task: strawberry.ID | None = strawberry.field(
        default=None, description="The task that filled it, if one did"
    )


class EmptySlotInputModel(BaseModel):
    slot: str
    task: str | None = None


@pydantic.input(EmptySlotInputModel, description="Empty a slot filled with a label.")
class EmptySlotInput:
    slot: strawberry.ID
    task: strawberry.ID | None = None


class TeachRouteInputModel(BaseModel):
    mover: str
    from_slot: str
    to_slot: str
    handle: str = Field(min_length=1)
    empty: list[str] | None = None


@pydantic.input(
    TeachRouteInputModel,
    description="Say a mover can carry a thing from one slot to another; replaces what it was taught for that pair.",
)
class TeachRouteInput:
    mover: strawberry.ID
    from_slot: strawberry.ID
    to_slot: strawberry.ID
    handle: str = strawberry.field(
        description="The app's own name for it (a trajectory), handed back when the route is used."
    )
    empty: list[strawberry.ID] | None = strawberry.field(
        default=None, description="Slots that must be empty to use it (in the way)."
    )


class AnswerBookingInputModel(BaseModel):
    booking: str
    accept: bool
    reason: str | None = None


@pydantic.input(
    AnswerBookingInputModel,
    description="Answer being booked: accept or decline, with a reason. Advisory: the task runs at its time either way.",
)
class AnswerBookingInput:
    booking: strawberry.ID
    accept: bool
    reason: str | None = None


class BusySpanInputModel(BaseModel):
    start: datetime.datetime
    end: datetime.datetime


@pydantic.input(BusySpanInputModel, description="A span someone is busy, nothing else.")
class BusySpanInput:
    start: datetime.datetime
    end: datetime.datetime


class SetBusyInputModel(BaseModel):
    source: str = Field(min_length=1, description="The feed: 'outlook', 'ics:work'")
    start: datetime.datetime
    end: datetime.datetime
    spans: list[BusySpanInputModel]

    @model_validator(mode="after")
    def _inside(self) -> "SetBusyInputModel":
        if self.end <= self.start:
            raise ValueError("end must be after start")
        for span in self.spans:
            if span.end <= span.start:
                raise ValueError("A busy span ends after it starts")
        return self


@pydantic.input(
    SetBusyInputModel,
    description="Replace the caller's busy spans from one feed inside [start, end): busy times from their own calendar, pushed by an app acting for them.",
)
class SetBusyInput:
    source: str
    start: datetime.datetime
    end: datetime.datetime
    spans: list[BusySpanInput]
