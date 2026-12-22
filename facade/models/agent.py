from collections.abc import Iterable
from typing import TYPE_CHECKING

from authentikate.models import App, Client, Organization, Release, User
from django.contrib.auth import get_user_model
from django.db import models
from django.db.models.base import ModelBase
from django.db.models.functions import Now

from facade import enums

if TYPE_CHECKING:
    from facade.models.implementation import Implementation


class Lock(models.Model):
    # Declared for the type checker: Django adds a foreign key's id column without
    # saying so in a way it can read.
    request_id: int | None

    agent = models.ForeignKey(
        "Agent",
        on_delete=models.CASCADE,
        related_name="locks",
        help_text="The agent this lock belongs to",
    )
    key = models.CharField(
        max_length=2000, help_text="A unique identifier for this lock within the agent"
    )
    description = models.TextField(
        null=True, blank=True, help_text="A description for the Lock"
    )
    created_at = models.DateTimeField(
        auto_created=True, auto_now_add=True, db_default=Now()
    )
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())
    hold_by = models.ForeignKey(
        "Task",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="held_locks",
        help_text="The assigniation that currently holds this lock",
    )
    request = models.ForeignKey(
        "LockRequest",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="locks",
        help_text="What it was asked for with. NULL while held: an older agent's report about a task of its own",
    )

    class Meta:
        constraints = [
            # One row per lock key. It is upserted from two directions — the agent's socket
            # (``on_agent_lock``) and its registration, which run on different backends — and
            # ``update_or_create`` cannot dedupe what the database does not constrain. A second
            # row makes every later upsert raise ``MultipleObjectsReturned``, permanently.
            models.UniqueConstraint(
                fields=["agent", "key"], name="lock_unique_key_per_agent"
            ),
        ]


class LockRequest(models.Model):
    """Locks a task asked for (RFC-2, Part 6c): granted all together, gone when released.

    A thing's ``moving`` and a slot (``slot:<name>``, on its owner) are the server's to grant;
    any other lock is its agent's, which is asked.
    """

    task = models.ForeignKey(
        "Task",
        on_delete=models.CASCADE,
        related_name="lock_requests",
        help_text="The task that is to have them",
    )
    request = models.CharField(
        max_length=200,
        help_text="The id of the REQUEST_LOCKS, or what the server took them for",
    )
    answer = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Whether the task's agent waits for an answer",
    )
    wants = models.JSONField(
        default=list,
        db_default=[],
        help_text="[{agent, key, from?, asked?}]: `from` the slot a thing must be in, `asked` once its agent was",
    )
    granted_at = models.DateTimeField(
        null=True, blank=True, help_text="When the task got them all; NULL: it waits"
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["task", "request"], name="lock_request_once_per_task"
            ),
        ]


class Agent(models.Model):
    # Declared for the type checker: Django adds these (a foreign key's id column, a
    # reverse relation's manager) without saying so in a way it can read.
    app_id: int
    client_id: int
    organization_id: int
    release_id: int
    user_id: int
    implementations: "models.Manager[Implementation]"
    app = models.ForeignKey(
        App,
        on_delete=models.CASCADE,
        related_name="agents",
        help_text="The app this agent belongs to (agents are part of an app and are NOT associated only with a release)",
    )
    hash = models.CharField(
        max_length=1000,
        help_text="The hash of the Agent (comparing the hash can be used to check if the agent has changed in a definition way)",
    )
    release = models.ForeignKey(
        Release,
        on_delete=models.CASCADE,
        related_name="agents",
        help_text="The release this agent belongs to (agents are part of a release and are NOT associated only with an app)",
    )
    name = models.CharField(
        max_length=2000,
        help_text="The name the agent declares for itself, written at every registration.",
        default="Nana",
        db_default="Nana",
    )
    display_name = models.CharField(
        max_length=2000,
        null=True,
        blank=True,
        help_text="The name a user gave this agent. It wins over the declared name, and registration never touches it.",
    )
    description = models.TextField(
        null=True, blank=True, help_text="A description for the Agent"
    )
    extent = models.JSONField(
        null=True,
        blank=True,
        help_text="[x, y, z] in meters: the box it takes in a room, its origin the base centre (Y up, +Z front), as its app declared it or (a thing) as it was given. What makes it placeable; its default scene blok is drawn fitted into it.",
    )
    reach = models.JSONField(
        null=True,
        blank=True,
        help_text="What it could reach in theory, at its grip point and in its frame (meters, Y up): {outer, inner} a shell around its centre, or {extent} a box; posed by affine_matrix. Outside is impossible, inside only maybe. Null: unknown, unchecked.",
    )
    movable = models.BooleanField(
        default=False,
        db_default=False,
        help_text="It moves within its frame and reports where its body is, as its app declared.",
    )
    range = models.JSONField(
        null=True,
        blank=True,
        help_text="Where its body may go in its frame, as its app declared it (a rail): {extent, affine_matrix}, a box in meters, Y up. Null: unknown, unchecked.",
    )
    supervisor = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="The app that provisioned this agent's client (e.g. 'plugin_engine'), as lok signed it into the token of its last registration (the `act` claim of a mandate key an app issued). Null for an agent whose client nobody provisioned.",
    )
    hardware = models.JSONField(
        null=True,
        blank=True,
        help_text="What this agent's machine has (cpu_count, memory_mib, gpus), as it stated on its last registration. Self-declared, for showing an estimate.",
    )
    spec_version = models.CharField(
        max_length=100,
        null=True,
        blank=True,
        help_text="The arkitekt-spec the agent said on its last registration it runs (e.g. 8.0.0). Null for an agent that sends no REGISTER, such as a hook agent.",
    )
    features = models.JSONField(
        null=True,
        blank=True,
        help_text="What the agent said on its last registration it implements beyond the base protocol (e.g. 'state_requires'). A task with state requirements is only assigned to an agent that says it tests them.",
    )
    user = models.ForeignKey(
        User,
        on_delete=models.CASCADE,
        help_text="The user this Agent belongs to",
    )
    installed_at = models.DateTimeField(
        auto_created=True, auto_now_add=True, db_default=Now()
    )
    active_connection_id = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="Identifies the websocket connection currently owning this Agent, and is the fencing token of the executor write-lease: written on every claim (connect), cleared on every revoke (stale sweep). A connection renews its lease with a compare-and-set on it, so a displaced or revoked connection's heartbeat matches no row and the connection terminates itself.",
    )
    active_session_id = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="The executor process's volatile session id from the last connect. On reconnect, a matching session means the same process survived (reclaim in-flight work); a different session means a fresh process (fail-and-cascade the orphaned work).",
    )
    kind = models.CharField(
        max_length=1000,
        choices=[(tag, tag.value) for tag in enums.AgentKind],
        default=enums.AgentKind.WEBSOCKET,
        help_text="The kind of this Agent",
        db_default="WEBSOCKET",
    )
    hook_url = models.CharField(
        max_length=1000,
        help_text="The webhook URL for this Agent (only if webhook)",
        null=True,
        blank=True,
    )
    hook_url_secret = models.CharField(
        max_length=1000,
        help_text="The webhook URL secret for this Agent (only if webhook)",
        null=True,
        blank=True,
    )
    connected = models.BooleanField(
        default=False,
        help_text="Is this Agent connected to the backend",
        db_default=False,
    )
    last_seen = models.DateTimeField(
        help_text="The last time this Agent was seen", null=True
    )
    pinned_by = models.ManyToManyField(
        get_user_model(),
        related_name="pinned_agents",
        blank=True,
        help_text="The users that pinned this Agent",
    )
    client = models.ForeignKey(
        Client,
        on_delete=models.CASCADE,
        related_name="agents",
        help_text="The client (app instance) this Agent runs as",
    )
    organization = models.ForeignKey(
        Organization,
        on_delete=models.CASCADE,
        help_text="The organization this Agent belongs to",
    )
    blocked = models.BooleanField(
        default=False,
        help_text="If this Agent is blocked, it will not be used for provision, nor will it be able to provide",
        db_default=False,
    )
    granted_scopes = models.JSONField(
        default=list,
        db_default=[],
        help_text="The scopes of the token the agent last registered with: which of its calls and bloks takt lets through (`rekuest_dependency_call`, `rekuest_dynamic_call`, `rekuest_dynamic_ask`, `rekuest_dynamic_inform`). Rewritten at every registration.",
    )

    class Meta:
        permissions = [("can_provide_on", "Can provide on this Agent")]
        constraints = [
            models.UniqueConstraint(
                fields=["client", "user", "organization"],
                name="one_agent_per_client_user_organization",
            )
        ]

    # The executor lease. takt's (``takt/crates/facade/src/persist/leases.rs``): its claim,
    # renew, release and revoke are the only writers.
    LEASE_FIELDS = frozenset(
        {"connected", "last_seen", "active_connection_id", "active_session_id"}
    )

    def save(
        self,
        *,
        force_insert: bool | tuple[ModelBase, ...] = False,
        force_update: bool = False,
        using: str | None = None,
        update_fields: Iterable[str] | None = None,
    ) -> None:
        """A save that names no fields never touches the lease.

        ``agent.save()`` writes EVERY column from whatever snapshot the instance was loaded with.
        With several backends that snapshot is routinely stale: an operator renames or unblocks an
        agent on one process while another claims or revokes its lease, and the late full-row
        save silently restores the old ``active_connection_id`` — un-fencing a connection whose in-flight
        work was already failed — or flips ``connected`` back. So a bare save of an existing row
        is narrowed to everything *except* :attr:`LEASE_FIELDS`. Lease writers are unaffected:
        they always pass ``update_fields``.
        """
        fields = update_fields
        if not self._state.adding and fields is None and not force_insert:
            fields = [
                f.name
                for f in self._meta.concrete_fields
                if not f.primary_key and f.name not in self.LEASE_FIELDS
            ]
        super().save(
            force_insert=force_insert,
            force_update=force_update,
            using=using,
            update_fields=fields,
        )

    def __str__(self) -> str:
        return f"{self.name}"


class MemoryShelve(models.Model):
    """A shelve is a collection of shelved items that are
    related to each other. Shelves are used to group shelved
    items together and provide a way to access them.

    Shelves are not directly accessible by the user, but are
    used by the agent to store and manage shelved items.

    """

    organization = models.ForeignKey(
        "authentikate.Organization",
        on_delete=models.CASCADE,
        related_name="memory_shelves",
        help_text="The organization this MemoryShelve belongs to. Access is scoped to it.",
    )
    agent = models.OneToOneField(
        Agent,
        on_delete=models.CASCADE,
        help_text="The associated agent for this memory shelve",
        related_name="memory_shelve",
    )

    name = models.CharField(max_length=1000)
    description = models.TextField()
    creator = models.ForeignKey(
        get_user_model(),
        on_delete=models.CASCADE,
        related_name="shelves",
        help_text="The user that created this Shelf",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())


class MemoryDrawer(models.Model):
    """A shelve is a collection of shelved items that are
    related to each other. Shelves are used to group shelved
    items together and provide a way to access them.

    Shelves are not directly accessible by the user, but are
    used by the agent to store and manage shelved items.

    """

    shelve = models.ForeignKey(
        MemoryShelve,
        on_delete=models.CASCADE,
        help_text="The associated shelve for this drawer",
        related_name="drawers",
    )
    resource_id = models.CharField(
        max_length=1000,
        help_text="The resource id of this drawer",
        null=True,
        blank=True,
    )
    identifier = models.CharField(
        max_length=1000,
        help_text="The identifier of this drawer",
    )
    label = models.CharField(max_length=1000, null=True)
    description = models.TextField(null=True)
    agent_minted = models.BooleanField(
        default=False,
        help_text="The agent minted this drawer's reference (a numbered SHELVE): the agent addresses it by resource_id, and COLLECT names it by resource_id. False for drawers of older agents, which reference the pk.",
        db_default=False,
    )
    root_task = models.BigIntegerField(
        null=True,
        blank=True,
        db_index=True,
        help_text="The id of the root task it was shelved under: when that ends, takt has the agent drop it. NULL for one shelved outside a task or over GraphQL. Not a foreign key: takt deletes tasks with SQL of its own.",
    )

    class Meta:
        constraints = [
            # ``shelve_in_memory_drawer`` upserts on (shelve, resource_id); without this two
            # concurrent shelvings of one resource create two drawers and every later upsert
            # raises. Partial: ``resource_id`` is nullable and NULLs are not a duplicate.
            models.UniqueConstraint(
                fields=["shelve", "resource_id"],
                condition=models.Q(resource_id__isnull=False),
                name="drawer_unique_resource_per_shelve",
            ),
        ]


class Command(models.Model):
    """What the server has for a socket agent and must not lose: an ``ASSIGN``, what steers it,
    the answer to a request, an event of a task the agent assigned (takt/docs/journal.md,
    "Commands: the other direction").

    Written in the transaction that makes it true and deleted when the agent's ``COMMAND_ACK``
    covers it. ``pos`` is given by the connection that sends it, not by whoever writes it: a
    row that commits late is numbered late, so an agent never sees a position below one it
    already handled. takt reads and writes this table; the Python server never does.
    """

    agent = models.ForeignKey(Agent, on_delete=models.CASCADE, related_name="commands")
    pos = models.PositiveBigIntegerField(
        null=True,
        blank=True,
        help_text="The command's position in the agent's stream. NULL until the connection holding the agent's lease numbers it.",
    )
    kind = models.CharField(
        max_length=64,
        help_text="The frame's type (ASSIGN, CANCEL, ASSIGN_RESPONSE, ...), or EVENT for the mirror of a task event.",
    )
    task = models.BigIntegerField(
        null=True,
        blank=True,
        help_text="The id of the task the command is about, if it is about one. Not a foreign key: takt deletes tasks with SQL of its own.",
    )
    event = models.BigIntegerField(
        null=True,
        blank=True,
        help_text="For an EVENT: the id of the TaskEvent it mirrors. The frame is built from that row when it is sent.",
    )
    frame = models.TextField(
        null=True,
        blank=True,
        help_text="The serialized frame, without its position. NULL for an EVENT.",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())

    class Meta:
        indexes = [
            models.Index(fields=["agent", "pos"], name="command_agent_pos"),
            models.Index(fields=["task", "kind"], name="command_task_kind"),
        ]


class CommandCursor(models.Model):
    """The last position given out in an agent's command stream. Only ever raised."""

    agent = models.OneToOneField(
        Agent, on_delete=models.CASCADE, related_name="command_cursor"
    )
    numbered = models.PositiveBigIntegerField(
        default=0,
        db_default=0,
        help_text="The highest position a command of this agent was given.",
    )
