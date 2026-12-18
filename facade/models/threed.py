from authentikate.models import Organization
from django.contrib.auth import get_user_model
from django.db import models
from django.db.models import Q
from django.db.models.functions import Now


class Space(models.Model):
    """A room: where the organization keeps its devices, for every view that places them.

    Which devices a 3D view shows is the action's (its ``<Space room=...>`` blok places the
    run's dependencies); where each one stands is kept here, shared by everyone, so a device
    moved by one viewer stands there for all. A space is found again by its ``reference`` (the
    blok's ``room``, a URI for one room of the organization or an app-scoped key) and is made
    the first time someone keeps a pose in it.
    """

    name = models.CharField(max_length=2000)
    reference = models.CharField(
        max_length=2000,
        null=True,
        blank=True,
        help_text="What finds the room again: a blok's `room` (a URI such as `room:helsinki-lab`, or `app/<identifier>/<key>` for an app's own). One per organization.",
    )
    description = models.TextField(null=True, blank=True)
    creator = models.ForeignKey(
        get_user_model(),
        on_delete=models.CASCADE,
        related_name="spaces",
        help_text="The user that first kept a pose in this space",
    )
    organization = models.ForeignKey(
        Organization,
        on_delete=models.CASCADE,
        related_name="spaces",
        help_text="The organization this Space belongs to",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["organization", "reference"],
                condition=Q(reference__isnull=False),
                name="space_reference_unique_per_organization",
            ),
        ]


class Slot(models.Model):
    """A named place to put one thing (RFC-2): an area of an agent or a thing, never a room.

    Its pose is its origin relative to its owner, its extent a box from there. An agent's
    app declares its slots (``declared``, replaced at each registration); a thing gets its
    design's, or is given them by hand.
    """

    # Declared for the type checker: Django adds a foreign key's id column without
    # saying so in a way it can read.
    agent_id: int

    agent = models.ForeignKey(
        "Agent",
        on_delete=models.CASCADE,
        related_name="slots",
        help_text="The agent or thing it belongs to: it moves with it. A room has none",
    )
    name = models.CharField(max_length=200)
    affine_matrix = models.JSONField(
        null=True,
        blank=True,
        help_text="Where a thing's base centre goes, fixed in its owner's frame (a contract: never moved by its owner): a 4x4 affine matrix, row-major, in meters with Y up. Null: it moves with its owner (`anchor`), so no route ends there",
    )
    anchor = models.CharField(
        max_length=200,
        null=True,
        blank=True,
        help_text="The point of its owner's scene blok (an `Anchor`) it is drawn at. Drawn only, never trusted",
    )
    reachable_when = models.JSONField(
        null=True,
        blank=True,
        help_text="What its owner's own state must hold for a route to end at its pose: [{state, path, operator, value}]. Null: always",
    )
    locks = models.JSONField(
        null=True,
        blank=True,
        help_text="Its owner's locks whoever reaches into it needs (['motion']). Null: none",
    )
    extent = models.JSONField(
        null=True,
        blank=True,
        help_text="[x, y, z] in meters: its box, centred on its origin and rising from it. Null: a point",
    )
    seat_tolerance = models.FloatField(
        null=True,
        blank=True,
        help_text="Set: a thing seats in it, its width and depth matching the box's within this many meters, no taller. Null: whatever fits in the box",
    )
    declared = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Declared by its agent's app: replaced when it registers",
    )
    dynamic = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Made where a thing was put down on a thing with dynamic slots; gone when nothing is in it any more (a database trigger)",
    )
    creator = models.ForeignKey(
        get_user_model(), on_delete=models.SET_NULL, null=True, blank=True
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    posed_at = models.DateTimeField(
        db_default=Now(),
        help_text="When its pose or extent last changed: a route taught before it is stale",
    )

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["agent", "name"], name="slot_unique_name_per_agent"
            ),
        ]

    def __str__(self) -> str:
        return self.name


class Occupancy(models.Model):
    """A slot filled with something nobody tells apart (tips, buffer): a label, not a thing.

    Kept as history: the open one (``emptied_at`` null) is what fills it now.
    """

    slot = models.ForeignKey(Slot, on_delete=models.CASCADE, related_name="fills")
    label = models.CharField(max_length=200, help_text="What fills it: 'tips'")
    note = models.TextField(null=True, blank=True)
    filled_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    emptied_at = models.DateTimeField(null=True, blank=True)
    task = models.ForeignKey(
        "Task",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="+",
        help_text="The task that filled it, if one did",
    )
    creator = models.ForeignKey(
        get_user_model(), on_delete=models.SET_NULL, null=True, blank=True
    )

    class Meta:
        indexes = [
            models.Index(
                fields=["slot"],
                condition=Q(emptied_at__isnull=True),
                name="occupancy_open_idx",
            )
        ]


class Placement(models.Model):
    """Where someone left an agent in a space: its pose, the same for every viewer."""

    # Declared for the type checker: Django adds a foreign key's id column without
    # saying so in a way it can read.
    space_id: int
    slot_id: int | None
    agent_id: int

    space = models.ForeignKey(
        Space, on_delete=models.CASCADE, related_name="placements"
    )
    agent = models.ForeignKey(
        "Agent", on_delete=models.CASCADE, related_name="placements"
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())
    role = models.CharField(
        max_length=1000,
        help_text="The dependency key the agent was placed under when its pose was kept (`robot`)",
    )
    affine_matrix = models.JSONField(
        help_text="Where the agent stands: a 4x4 affine matrix, row-major, in meters with Y up, from the agent's model into the space",
        null=True,
        blank=True,
    )
    slot = models.ForeignKey(
        Slot,
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="placements",
        help_text="The slot it was put in: its pose is relative to the slot's origin",
    )
    on = models.ForeignKey(
        "Agent",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="carrying",
        help_text="The agent it sits on (a gripper, a rack): it moves with it; its pose is relative to it",
    )
    state = models.CharField(
        max_length=10,
        choices=[("PLACED", "Placed"), ("MOVING", "Moving"), ("UNSURE", "Unsure")],
        default="PLACED",
        db_default="PLACED",
        help_text="PLACED: last known here; MOVING: being carried to `moving_to`; UNSURE: a move into or out of here failed",
    )
    moving_to = models.ForeignKey(
        Slot,
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="+",
        help_text="While MOVING: the slot it is being carried to",
    )
    state_task = models.ForeignKey(
        "Task",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="+",
        help_text="The task that moved it last, or is moving it",
    )
    range = models.JSONField(
        null=True,
        blank=True,
        help_text="Where a movable agent's body may go from here, as a person set it: {extent, affine_matrix}. Wins over what its app declared.",
    )

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["space", "agent"], name="placement_one_per_agent_and_space"
            ),
            # A frame is in one room at a time: placed in another, it leaves this one.
            models.UniqueConstraint(fields=["agent"], name="placement_one_per_agent"),
        ]


class Body(models.Model):
    """Where a movable agent is within its frame (RFC-2 6b), as only the agent itself reports.

    Apart from its placement, which a person sets: reporting makes no route stale.
    """

    agent = models.OneToOneField("Agent", on_delete=models.CASCADE, related_name="body")
    affine_matrix = models.JSONField(
        null=True,
        blank=True,
        help_text="Its pose in its frame: a 4x4 affine matrix, row-major, in meters with Y up. Null: it never said",
    )
    state = models.CharField(
        max_length=10,
        choices=[("PLACED", "Placed"), ("MOVING", "Moving"), ("UNSURE", "Unsure")],
        default="PLACED",
        db_default="PLACED",
        help_text="PLACED: it stands there; MOVING: on its way to `moving_to`; UNSURE: a move failed",
    )
    moving_to = models.JSONField(
        null=True,
        blank=True,
        help_text="While MOVING: the pose it goes to, if it said",
    )
    task = models.ForeignKey(
        "Task",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="+",
        help_text="The task that moved it last, or is moving it",
    )
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())


class TaughtRoute(models.Model):
    """How a mover carries a thing from one slot to another, as its app was taught (RFC-2).

    Counts while it is newer than the placements of the mover and of both slots' owners, and
    than both slots' poses.
    """

    mover_id: int
    mover = models.ForeignKey(
        "Agent", on_delete=models.CASCADE, related_name="taught_routes"
    )
    from_slot = models.ForeignKey(Slot, on_delete=models.CASCADE, related_name="+")
    to_slot = models.ForeignKey(Slot, on_delete=models.CASCADE, related_name="+")
    handle = models.CharField(
        max_length=1000,
        help_text="The app's own name for it (a trajectory): handed back when the route is used",
    )
    conditions = models.JSONField(
        null=True,
        blank=True,
        help_text="What must hold to use it: {empty: [slot ids], state: [requirements on the mover's state]}",
    )
    points = models.JSONField(
        null=True,
        blank=True,
        help_text="The poses it passes, if its app said: row-major 4x4s in the mover's frame (meters, Y up), to draw",
    )
    taught_at = models.DateTimeField(auto_now=True, db_default=Now())
    taught_by = models.ForeignKey(
        get_user_model(), on_delete=models.SET_NULL, null=True, blank=True
    )

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["mover", "from_slot", "to_slot"], name="taught_route_unique"
            ),
        ]
