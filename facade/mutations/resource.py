"""Booking profiles, things, slots and people's bookings (RFC-2), in the caller's organization.

A link is an opaque pointer to what an agent is in another service: kept, never read. Linking a
profile gives it the bookings already made of that thing.
"""

import datetime
import math
from typing import cast

import strawberry
from django.db import transaction
from kante.types import Info

from facade import asset_store, enums, humans, inputs, models, thing_blok, things, types
from facade.caller_context import CallerContext
from facade.types.base import scoped_get


def _agent(info: Info, id: str) -> models.Agent:
    try:
        return models.Agent.objects.get(
            id=id, organization=info.context.request.organization
        )
    except models.Agent.DoesNotExist:
        raise PermissionError(f"No agent {id} in your organization.") from None


def _adopt_bookings(resource: models.Resource) -> None:
    """Give the profile the bookings of what it links, and of its agent, made before it."""
    pairs = [("@rekuest/agent", str(resource.agent_id))]
    if resource.link_identifier is not None and resource.link_object is not None:
        pairs.append((resource.link_identifier, resource.link_object))
    for identifier, object in pairs:
        models.Booking.objects.filter(
            organization_id=resource.organization_id,
            identifier=identifier,
            object=object,
            resource__isnull=True,
        ).update(resource=resource)


def _save_linked(resource: models.Resource) -> None:
    """Save it; a link another profile has is refused. Bookings it took by an old link stay."""
    if (
        resource.link_identifier is not None
        and models.Resource.objects.filter(
            organization_id=resource.organization_id,
            link_identifier=resource.link_identifier,
            link_object=resource.link_object,
        )
        .exclude(pk=resource.pk)
        .exists()
    ):
        raise ValueError(
            f"Another profile is {resource.link_identifier}:{resource.link_object} already."
        )
    resource.save()
    _adopt_bookings(resource)


def create_resource(info: Info, input: inputs.CreateResourceInput) -> types.Resource:
    """Make an agent bookable; with a link, it takes that thing's bookings."""
    data = input.to_pydantic()
    agent = _agent(info, data.agent)
    if models.Resource.objects.filter(agent=agent).exists():
        raise ValueError(f"Agent {agent.pk} has a profile already: change it instead.")
    with transaction.atomic():
        resource = models.Resource(
            organization=info.context.request.organization,
            agent=agent,
            capacity=data.capacity,
            link_identifier=data.link_identifier,
            link_object=data.link_object,
            timezone=data.timezone,
            weekly=[o.model_dump() for o in data.weekly]
            if data.weekly is not None
            else None,
            creator=info.context.request.user,
        )
        _save_linked(resource)
    return cast("types.Resource", resource)


def update_resource(info: Info, input: inputs.UpdateResourceInput) -> types.Resource:
    """Set what is given, empty what ``clear`` names."""
    data = input.to_pydantic()
    resource = scoped_get(models.Resource, info, data.id)
    for name in ("capacity", "timezone"):
        value = getattr(data, name)
        if value is not None:
            setattr(resource, name, value)
    if data.weekly is not None:
        resource.weekly = [o.model_dump() for o in data.weekly]
    if data.link_identifier is not None:
        resource.link_identifier, resource.link_object = (
            data.link_identifier,
            data.link_object,
        )
    for name in data.clear or []:
        if name == "link":
            resource.link_identifier = resource.link_object = None
        else:
            setattr(resource, name, None)
    with transaction.atomic():
        _save_linked(resource)
    return cast("types.Resource", resource)


def delete_resource(info: Info, id: strawberry.ID) -> strawberry.ID:
    """Make an agent unbookable again. Its bookings stay, of the thing they name."""
    scoped_get(models.Resource, info, id).delete()
    return id


def block_resource(info: Info, input: inputs.BlockResourceInput) -> types.ResourceBlock:
    """Close a profile for a span."""
    data = input.to_pydantic()
    block = models.ResourceBlock.objects.create(
        resource=scoped_get(models.Resource, info, data.resource),
        start=data.start,
        end=data.end,
        reason=data.reason,
        creator=info.context.request.user,
    )
    return cast("types.ResourceBlock", block)


def unblock_resource(info: Info, id: strawberry.ID) -> strawberry.ID:
    """Reopen a span closed here. A busy feed's blocks are its feed's to change."""
    block = scoped_get(models.ResourceBlock, info, id, field="resource__organization")
    if block.source is not None:
        raise PermissionError(f"This block comes from {block.source}: change it there.")
    block.delete()
    return id


def create_thing(info: Info, input: inputs.CreateThingInput) -> types.Agent:
    """A new thing; ``made_from`` remembers the design it was made from, ``space`` places it.

    Placed in a room, it has no pose yet: where in the room is said later (``place``, or a 3D view).
    """
    data = input.to_pydantic()
    space = (
        scoped_get(models.Space, info, data.space) if data.space is not None else None
    )
    source = data.source.model_dump(exclude_none=True) if data.source else None
    made_from = (data.made_from or "").strip() or None
    agent = things.create_thing(
        CallerContext.from_info(info),
        name=data.name,
        label=data.label,
        description=data.description,
        model=data.model,
        source=source,
        made_from=made_from,
    )
    extent = data.extent if data.extent is not None else data.footprint
    if extent is not None:
        agent.extent = _box(extent)
        agent.save(update_fields=["extent"])
    if data.dynamic_slots:
        models.Thing.objects.filter(agent=agent).update(dynamic_slots=True)
    identity = [[1.0 if r == c else 0.0 for c in range(4)] for r in range(4)]
    if any(s.anchor or s.reachable_when or s.locks for s in data.slots or []):
        raise ValueError(
            "A thing moves none of its slots, has no state and no locks: pose them."
        )
    for slot in data.slots or []:
        models.Slot.objects.create(
            agent=agent,
            name=slot.name.strip(),
            affine_matrix=_pose(slot.affine_matrix or identity),
            extent=_box(slot.extent) if slot.extent else None,
            seat_tolerance=slot.seat_tolerance,
            creator=info.context.request.user,
        )
    # Its model, declared as its asset: a coordinator uploads the bytes (a thing holds none).
    asset_store.declare_thing_model(agent, data.model)
    thing_blok.draw_thing(agent)
    if space is not None:
        # The role the `place` builtin keeps a thing under (takt things.rs).
        models.Placement.objects.create(
            space=space, agent=agent, role="place", affine_matrix=None
        )
        space.save(update_fields=["updated_at"])
    return cast("types.Agent", agent)


def update_thing(info: Info, input: inputs.UpdateThingInput) -> types.Agent:
    """Rename a thing, or change its label, description or model."""
    data = input.to_pydantic()
    agent = _agent(info, data.agent)
    if agent.kind != enums.AgentKind.THING.value:
        raise ValueError(f"Agent {agent.pk} is not a thing.")
    thing = models.Thing.objects.get(agent=agent)
    for name in ("label", "description", "model"):
        value = getattr(data, name)
        if value is not None:
            setattr(thing, name, value or None)
    extent = data.extent if data.extent is not None else data.footprint
    if extent is not None:
        agent.extent = _box(extent) if any(extent) else None
        agent.save(update_fields=["extent"])
    if data.dynamic_slots is not None:
        thing.dynamic_slots = data.dynamic_slots
    thing.save()
    if data.model is not None:
        asset_store.declare_thing_model(agent, data.model)
        thing_blok.draw_thing(agent)
    if data.name:
        agent.name = data.name
        agent.save(update_fields=["name"])
    return cast("types.Agent", agent)


def _pose(matrix: list[list[float]]) -> list[list[float]]:
    if (
        len(matrix) != 4
        or any(len(r) != 4 for r in matrix)
        or not all(math.isfinite(v) for r in matrix for v in r)
    ):
        raise ValueError(
            "A pose is 4 rows of 4 finite numbers, row-major, in meters with Y up."
        )
    return matrix


def _box(values: list[float]) -> list[float]:
    if len(values) != 3 or not all(math.isfinite(v) and v >= 0 for v in values):
        raise ValueError("A box is [x, y, z] in meters, none negative.")
    return values


def create_slot(info: Info, input: inputs.CreateSlotInput) -> types.Slot:
    """A slot of a thing; replaces one of that name. An app's agents declare their own slots,
    and a room has none: a bench is a thing."""
    data = input.to_pydantic()
    agent = _agent(info, data.thing)
    if agent.kind != enums.AgentKind.THING.value:
        raise ValueError(
            f"Agent {agent.pk} is not a thing: an app's agents declare their slots."
        )
    identity = [[1.0 if r == c else 0.0 for c in range(4)] for r in range(4)]
    slot, _ = models.Slot.objects.update_or_create(
        agent=agent,
        name=data.name.strip(),
        defaults=dict(
            affine_matrix=_pose(data.affine_matrix or identity),
            extent=_box(data.extent) if data.extent else None,
            seat_tolerance=data.seat_tolerance,
            creator=info.context.request.user,
        ),
    )
    return cast("types.Slot", slot)


def _slot(info: Info, id: str) -> models.Slot:
    organization = info.context.request.organization
    slot = models.Slot.objects.filter(pk=id, agent__organization=organization).first()
    if slot is None:
        raise ValueError(f"No slot {id}.")
    return slot


def delete_slot(info: Info, id: strawberry.ID) -> strawberry.ID:
    """Forget a thing's slot. What was in it keeps its pose."""
    slot = _slot(info, id)
    if slot.declared:
        raise PermissionError("Its app declares this slot: change it there.")
    slot.delete()
    return id


def fill_slot(info: Info, input: inputs.FillSlotInput) -> types.Occupancy:
    """Fill a slot with a label. One already in it is flagged (crowded), never refused."""
    data = input.to_pydantic()
    slot = _slot(info, data.slot)
    task = scoped_get(models.Task, info, data.task) if data.task else None
    fill = models.Occupancy.objects.create(
        slot=slot,
        label=data.label.strip(),
        note=data.note,
        task=task,
        creator=info.context.request.user,
    )
    return cast("types.Occupancy", fill)


def empty_slot(info: Info, input: inputs.EmptySlotInput) -> types.Slot:
    """Empty a slot of its labels. Things placed in it stay: they move with `place`."""
    data = input.to_pydantic()
    slot = _slot(info, data.slot)
    models.Occupancy.objects.filter(slot=slot, emptied_at__isnull=True).update(
        emptied_at=datetime.datetime.now(datetime.UTC)
    )
    return cast("types.Slot", slot)


def teach_route(info: Info, input: inputs.TeachRouteInput) -> types.TaughtRoute:
    """Record what a mover was taught; teaching it again replaces it and makes it fresh."""
    data = input.to_pydantic()
    mover = _agent(info, data.mover)
    from_slot, to_slot = _slot(info, data.from_slot), _slot(info, data.to_slot)
    if from_slot.pk == to_slot.pk:
        raise ValueError("A route goes from one slot to another.")
    empty = [_slot(info, slot).pk for slot in data.empty or []]
    route, _ = models.TaughtRoute.objects.update_or_create(
        mover=mover,
        from_slot=from_slot,
        to_slot=to_slot,
        defaults=dict(
            handle=data.handle,
            conditions={"empty": empty} if empty else None,
            taught_by=info.context.request.user,
        ),
    )
    return cast("types.TaughtRoute", route)


def forget_route(info: Info, id: strawberry.ID) -> strawberry.ID:
    """Forget a taught route: the mover no longer carries things along it."""
    route = scoped_get(models.TaughtRoute, info, id, field="mover__organization")
    route.delete()
    return id


def answer_booking(info: Info, input: inputs.AnswerBookingInput) -> types.Booking:
    """Accept or decline being booked: only the person booked. Advisory, never a gate."""
    data = input.to_pydantic()
    booking = scoped_get(models.Booking, info, data.booking)
    person = booking.resource.agent if booking.resource else None
    if (
        person is None
        or person.kind != enums.AgentKind.HUMAN.value
        or person.user_id != info.context.request.user.id
    ):
        raise PermissionError("Only the person booked answers a booking.")
    booking.answer = "ACCEPTED" if data.accept else "DECLINED"
    booking.answer_reason = data.reason
    booking.answered_at = datetime.datetime.now(datetime.UTC)
    booking.save(update_fields=["answer", "answer_reason", "answered_at"])
    return cast("types.Booking", booking)


def set_busy(info: Info, input: inputs.SetBusyInput) -> list[types.ResourceBlock]:
    """Replace the caller's busy spans from ``source`` inside the window: their own calendar."""
    data = input.to_pydantic()
    context = CallerContext.from_info(info)
    agent = humans.ensure_human_agent(context)
    resource, _ = models.Resource.objects.get_or_create(
        agent=agent,
        defaults=dict(organization_id=agent.organization_id, creator=context.user),
    )
    with transaction.atomic():
        models.ResourceBlock.objects.filter(
            resource=resource,
            source=data.source,
            start__lt=data.end,
            end__gt=data.start,
        ).delete()
        blocks = models.ResourceBlock.objects.bulk_create(
            [
                models.ResourceBlock(
                    resource=resource,
                    start=max(span.start, data.start),
                    end=min(span.end, data.end),
                    source=data.source,
                    creator=context.user,
                )
                for span in data.spans
                if span.end > data.start and span.start < data.end
            ]
        )
    return cast("list[types.ResourceBlock]", blocks)
