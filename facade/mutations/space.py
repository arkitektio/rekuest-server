"""Rooms (spaces) and where agents stand in them, within the caller's organization.

A room is made by hand (``create_space``: a name, and the reference bloks find it by), or the
first time someone keeps a pose in a ``room`` nobody has yet. Nothing here decides what a 3D view
shows: an action's ``<Space room=...>`` blok places the run's dependencies. A pose is per agent,
the same for every viewer.
"""

import math
from typing import cast

import strawberry
from django.db import transaction
from django.utils.text import slugify
from kante.types import Info

from facade import enums, inputs, models, types
from facade.extent import extent_of, is_placeable
from facade.locks import refuse_while_moved
from facade.types.threed import misfit, occupants

#: How many carriers deep a thing may sit (a plate on a holder on a rack on a robot), as takt counts.
MAX_DEPTH = 16


def _affine(matrix: list[list[float]]) -> list[list[float]]:
    """A pose: a 4x4 matrix of finite numbers."""
    if (
        len(matrix) != 4
        or any(len(row) != 4 for row in matrix)
        or not all(math.isfinite(value) for row in matrix for value in row)
    ):
        raise ValueError(
            "A pose is 4 rows of 4 finite numbers, row-major, in meters with Y up."
        )
    return matrix


def _room(room: str) -> str:
    reference = room.strip()
    if not reference:
        raise ValueError("A room has a reference (a blok's `room`).")
    return reference


def _free_reference(organization: object, name: str) -> str:
    """A room reference made from ``name`` (``room:lab-214``), numbered when it is taken."""
    base = f"room:{slugify(name) or 'room'}"
    taken = set(
        models.Space.objects.filter(
            organization=organization, reference__startswith=base
        ).values_list("reference", flat=True)
    )
    reference, number = base, 2
    while reference in taken:
        reference, number = f"{base}-{number}", number + 1
    return reference


def create_space(info: Info, input: inputs.CreateSpaceInput) -> types.Space:
    """A new room, empty: things are placed in it, bloks find it by its reference."""
    data = input.to_pydantic()
    organization = info.context.request.organization
    name = data.name.strip()
    if not name:
        raise ValueError("A room has a name.")
    if data.reference and data.reference.strip():
        reference = _room(data.reference)
        if models.Space.objects.filter(
            organization=organization, reference=reference
        ).exists():
            raise ValueError(f"There is a room {reference!r} already.")
    else:
        reference = _free_reference(organization, name)
    space = models.Space.objects.create(
        organization=organization,
        reference=reference,
        name=name,
        description=(data.description or "").strip() or None,
        creator=info.context.request.user,
    )
    return cast("types.Space", space)


IDENTITY = [[1.0 if r == c else 0.0 for c in range(4)] for r in range(4)]


def _check_carrier(
    space: models.Space, agent: models.Agent, carrier: models.Agent
) -> None:
    """``carrier`` may take ``agent``: not itself, standing in this room, not carried by it."""
    if carrier.pk == agent.pk:
        raise ValueError("A thing cannot sit on itself.")
    if not models.Placement.objects.filter(space=space, agent=carrier).exists():
        raise ValueError(f"{carrier.name} is not in this room: put it there first.")
    at = carrier.pk
    for _ in range(MAX_DEPTH):
        below = (
            models.Placement.objects.filter(space=space, agent_id=at)
            .values_list("on_id", flat=True)
            .first()
        )
        if below is None:
            break
        if below == agent.pk:
            raise ValueError(
                f"{carrier.name} sits on {agent.name}: it cannot also carry it."
            )
        at = below


def _seat(space: models.Space, agent: models.Agent, slot_id: str) -> models.Slot:
    """The slot ``agent`` is seated in, as takt's ``place`` checks it: of an agent standing in
    this room, never of itself or of what it carries, empty, and one it fits."""
    slot = (
        models.Slot.objects.filter(pk=slot_id, agent__organization=space.organization)
        .select_related("agent")
        .first()
    )
    if slot is None:
        raise PermissionError(f"No slot {slot_id} in your organization.")
    carrier = slot.agent
    _check_carrier(space, agent, carrier)
    taken = (
        occupants(slot)
        - models.Placement.objects.filter(slot=slot, agent=agent).count()
    )
    if taken > 0:
        raise ValueError(f"The slot {slot.name} of {carrier.name} is taken.")
    if (why := misfit(extent_of(agent), slot)) is not None:
        raise ValueError(
            f"{agent.name} does not fit {slot.name} of {carrier.name}: {why}."
        )
    return slot


def _spot(
    info: Info,
    space: models.Space,
    agent: models.Agent,
    carrier_id: str,
    pose: list[list[float]],
) -> models.Slot:
    """The dynamic slot ``agent`` is put down in on ``carrier_id``, at ``pose`` in its frame:
    the one it sits in there already, moved, else a new one the size of the agent."""
    carrier = models.Agent.objects.filter(
        pk=carrier_id, organization=space.organization
    ).first()
    if carrier is None:
        raise PermissionError(f"No agent {carrier_id} in your organization.")
    if not models.Thing.objects.filter(agent=carrier, dynamic_slots=True).exists():
        raise ValueError(f"{carrier.name} has fixed slots: put it in one of them.")
    _check_carrier(space, agent, carrier)
    extent = extent_of(agent)
    current = (
        models.Placement.objects.filter(
            space=space, agent=agent, slot__dynamic=True, slot__agent=carrier
        )
        .select_related("slot")
        .first()
    )
    if current is not None and current.slot is not None:
        current.slot.affine_matrix = pose
        current.slot.extent = extent
        current.slot.save(update_fields=["affine_matrix", "extent"])
        return current.slot
    taken = set(
        models.Slot.objects.filter(agent=carrier).values_list("name", flat=True)
    )
    number = 1
    while f"spot {number}" in taken:
        number += 1
    return models.Slot.objects.create(
        agent=carrier,
        name=f"spot {number}",
        affine_matrix=pose,
        extent=extent,
        dynamic=True,
        creator=info.context.request.user,
    )


def save_placement(info: Info, input: inputs.SavePlacementInput) -> types.Placement:
    """Keep where an agent stands in the space ``room`` names, making that space if none has it yet.

    In a slot (``slot``) it sits on the slot's agent, its pose from the slot's origin; put down
    on a thing with dynamic slots (``on``), a slot is made where it lands (or its slot there
    moved) and it sits in that; with neither it stands in the room itself. An agent is in one
    room at a time (its frame is): placed here, it leaves every other room. Only an agent with
    an extent is placed; one placed before it needed one is still moved where it is.
    """
    data = input.to_pydantic()
    organization = info.context.request.organization
    reference = _room(data.room)
    try:
        agent = models.Agent.objects.get(id=data.agent, organization=organization)
    except models.Agent.DoesNotExist:
        raise PermissionError(f"No agent {data.agent} in your organization.") from None
    # Its extent is what is drawn and found again: without one it is not put in a room.
    if (
        not is_placeable(agent)
        and not models.Placement.objects.filter(
            agent=agent, space__organization=organization, space__reference=reference
        ).exists()
    ):
        raise ValueError(
            f"{agent.name} has no size yet: give it one (a thing) or have its app declare its extent before placing it."
        )
    pose = _affine(data.affine_matrix)
    if data.slot is not None and data.on is not None:
        raise ValueError(
            "Give the slot it sits in, or the thing it is put down on: not both."
        )
    with transaction.atomic():
        space, _ = models.Space.objects.get_or_create(
            organization=organization,
            reference=reference,
            defaults=dict(name=reference, creator=info.context.request.user),
        )
        slot = None
        if data.slot is not None:
            slot = _seat(space, agent, data.slot)
        elif data.on is not None:
            slot = _spot(info, space, agent, data.on, pose)
            pose = IDENTITY  # at its slot's origin, which is where it landed
        refuse_while_moved(agent, slot)
        was = models.Placement.objects.filter(agent=agent).first()
        moved = was is not None and (
            was.space_id != space.pk
            or was.affine_matrix != pose
            or was.slot_id != (slot.pk if slot is not None else None)
        )
        models.Placement.objects.filter(agent=agent).exclude(space=space).delete()
        placement, _ = models.Placement.objects.update_or_create(
            space=space,
            agent=agent,
            defaults=dict(
                role=data.role,
                affine_matrix=pose,
                slot=slot,
                on=slot.agent if slot is not None else None,
                state="PLACED",
                moving_to=None,
            ),
        )
        # A device's frame placed anew: whether its things are still in its slots, a person
        # checks. A thing (a bench, a rack) carries what is on it along.
        if moved and agent.kind != enums.AgentKind.THING.value:
            models.Placement.objects.filter(
                space=space, on=agent, state="PLACED"
            ).update(state="UNSURE")
        space.save(update_fields=["updated_at"])
    return cast("types.Placement", placement)


def set_range(info: Info, input: inputs.SetRangeInput) -> types.Placement:
    """Say where a movable agent's body may go from where it is placed; without an extent,
    what its app declared holds again. The placement itself stays, and its taught routes."""
    data = input.to_pydantic()
    placement = models.Placement.objects.filter(
        agent_id=data.agent, space__organization=info.context.request.organization
    ).first()
    if placement is None:
        raise ValueError("Place it in a room first.")
    if not placement.agent.movable:
        raise ValueError(f"{placement.agent.name} does not move within its frame.")
    if data.extent is None:
        placement.range = None
    else:
        if not all(math.isfinite(side) and side >= 0 for side in data.extent):
            raise ValueError("A range is [x, y, z] in meters, none below zero.")
        placement.range = {"extent": data.extent}
        if data.affine_matrix is not None:
            placement.range["affine_matrix"] = _affine(data.affine_matrix)
    # Past `save`: `updated_at` says when the frame was placed, which routes go stale by.
    models.Placement.objects.filter(pk=placement.pk).update(range=placement.range)
    return cast("types.Placement", placement)


def reset_placement(
    info: Info, input: inputs.ResetPlacementInput
) -> strawberry.ID | None:
    """Forget where an agent was left in a space, and what sits in its slots there (they leave
    with it, as a rack's plates do); the id of the forgotten placement, if there was one."""
    data = input.to_pydantic()
    placement = models.Placement.objects.filter(
        space__organization=info.context.request.organization,
        space__reference=_room(data.room),
        agent_id=data.agent,
    ).first()
    if placement is None:
        return None
    placement_id = placement.pk
    refuse_while_moved(placement.agent)
    with transaction.atomic():
        # What sits on it, however deep, leaves the room with it.
        carried, frontier = set(), {placement.agent_id}
        for _ in range(MAX_DEPTH):
            frontier = (
                set(
                    models.Placement.objects.filter(
                        space=placement.space, on_id__in=frontier
                    ).values_list("agent_id", flat=True)
                )
                - carried
            )
            if not frontier:
                break
            carried |= frontier
        models.Placement.objects.filter(
            space=placement.space, agent_id__in=carried
        ).delete()
        placement.delete()
    return strawberry.ID(str(placement_id))
