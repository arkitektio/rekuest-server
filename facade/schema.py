from collections.abc import Callable
from typing import (
    Annotated,
    Any,
    TypeAlias,
    TypedDict,
    TypeVar,
    Unpack,
    cast,
    overload,
)

import kante
import strawberry
import strawberry_django
from arkitekt_datalayer import mutations as datalayer_mutations
from arkitekt_datalayer.datalayer import load_config
from arkitekt_datalayer.scalars import SCALAR_MAP as dscalar_map
from arkitekt_service.collaborations import graphql as collaboration_types
from arkitekt_service.graphql import (
    CollaborationGate,
    TelemetryExtension,
    annotate_schema,
)
from authentikate.catch_alls import declare_catch_alls
from authentikate.strawberry import (
    AuthentikateExtension,
    AuthExtension,
    AuthSubscribeExtension,
)
from django.db.models import Q
from kante.types import Info
from kante.unions import unionElementOf
from strawberry.schema.config import StrawberryConfig
from strawberry.types.field import StrawberryField
from strawberry_django.mutations.fields import DjangoMutationBase
from strawberry_django.optimizer import DjangoOptimizerExtension

from embeddings.search import hybrid_search
from embeddings.strawberry import scalar_map as escalar_map
from facade import enums, models, mutations, queries, subscriptions, types
from facade.json_types import json_value
from facade.scalars import scalar_map as fscalar_map
from facade.types.base import scoped_get
from rekuest.contract import ADMIN, ALL, AUTOMATOR, COORDINATOR, EDITOR
from rekuest.logs import QuietErrorsSchema
from rekuest.service import service as rekuest_service
from rekuest_core import scalars as rscalars
from rekuest_core.constants import input_union_types, interface_types
from rekuest_core.scalars import scalar_map as rscalar_map

T = TypeVar("T")

#: What a resolver of this schema is: a function strawberry reads the signature of.
Resolver: TypeAlias = Callable[..., object]


class FieldOptions(TypedDict, total=False):
    """What a field of this schema is declared with, besides its scope and resolver."""

    description: str
    name: str
    pagination: bool


# strawberry_django.field's own typing, kept: with a resolver the field passes for what the
# resolver returns, without one for whatever attribute it is assigned to (Any).
@overload
def field(
    scope: str = "rekuest_read",
    *,
    resolver: Callable[..., T],
    guests: bool = False,
    **kwargs: Unpack[FieldOptions],
) -> T: ...


@overload
def field(
    scope: str = "rekuest_read",
    **kwargs: Unpack[FieldOptions],
) -> Any: ...  # noqa: ANN401  # pyright: ignore[reportExplicitAny]  the library's type for a resolver-less field


def field(
    scope: str = "rekuest_read",
    *,
    resolver: Resolver | None = None,
    guests: bool = False,
    **kwargs: Unpack[FieldOptions],
) -> object:
    """A field an app needs ``scope`` for (``rekuest_read``, unless it says otherwise).

    ``guests`` opens a root field that hands out no objects to a guest of the organization: the
    collaboration gate closes such a field to them otherwise.

    A ``StrawberryDjangoField``; the overloads say what it passes for.
    """
    extensions = [AuthExtension(scopes=[scope], allow_scoped=guests)]
    if resolver is None:
        return strawberry_django.field(extensions=extensions, **kwargs)
    return strawberry_django.field(resolver, extensions=extensions, **kwargs)


def mutation(
    scope: str,
    roles: list[str] | None = None,
    *,
    resolver: Resolver,
    description: str,
) -> DjangoMutationBase:
    """A write: an app needs ``scope`` for it, a member one of ``roles`` (``rekuest_editor`` unless it
    says otherwise; ``rekuest_admin`` holds every role)."""
    return strawberry_django.mutation(
        resolver,
        extensions=[AuthExtension(scopes=[scope], any_role_of=roles or [EDITOR])],
        description=description,
    )


def automation(*, resolver: Resolver, description: str) -> DjangoMutationBase:
    """A write to what runs actions on the organization's behalf: triggers, schedules and wiregrams.

    Only ``rekuest_automator`` may, not every editor: what it sets up runs without anyone there.
    """
    return mutation(
        scope="rekuest_automate",
        roles=[AUTOMATOR],
        resolver=resolver,
        description=description,
    )


def read_mutation(*, resolver: Resolver, description: str) -> DjangoMutationBase:
    """A mutation that changes nothing (it hands out read credentials, or writes a document down): a read."""
    return strawberry_django.mutation(
        resolver,
        extensions=[AuthExtension(scopes=["rekuest_read"])],
        description=description,
    )


def upload_mutation(*, resolver: Resolver, description: str) -> DjangoMutationBase:
    """A datalayer upload: an app needs ``rekuest_write``, a member one of the configured ``upload_roles``
    (``rekuest_editor`` when none are). Read once, at schema build."""
    return mutation(
        scope="rekuest_write",
        roles=load_config().upload_roles or [EDITOR],
        resolver=resolver,
        description=description,
    )


def subscription(
    scope: str = "rekuest_read",
    *,
    resolver: Resolver,
    description: str,
    session_topic: str | None = None,
) -> StrawberryField:
    """A subscription: what it streams is read, so an app needs ``rekuest_read`` for it.

    ``session_topic``: the topic of takt's caller session (``/session``) that follows the same
    thing, gap-free and resumed after a drop. Naming one deprecates the subscription: task
    assignment and watching moved to the session; what is not task or agent critical stays.
    """
    return strawberry.subscription(
        resolver,
        extensions=[AuthSubscribeExtension(scopes=[scope])],
        description=description,
        deprecation_reason=(
            f"Follow the caller session's `{session_topic}` topic on takt (`/session`) instead."
            if session_topic
            else None
        ),
    )


def _fetch(model: type[models.Task], id: strawberry.ID, info: Info) -> models.Task:
    """The task a full member names to put in (or take out of) a collaboration, of their organization.

    A task is all rekuest shares (``rekuest.service``): any other model is refused, though no other
    structure is bound for one to be named.
    """
    if model is not models.Task:
        raise ValueError(f"rekuest shares tasks, not {model.__name__}")
    return scoped_get(models.Task, info, id, field="agent__organization")


#: The collaborations of rekuest's tasks, which a guest of the organization is granted.
collaboration_api = collaboration_types.resolvers(fetch=_fetch)


def share_workflow(
    info: Info, input: collaboration_types.ShareWorkflowInput
) -> collaboration_types.WorkflowShare:
    """Put a workflow's task tree in a collaboration: the root task, of this organization, and every
    task it caused, as they are now.

    What a workflow made is said by the root's id alone (``rekuest.service``), so the root is
    looked up here first: one of another organization, or a task that is no root, is refused
    before anything is read under its id.
    """
    root = scoped_get(models.Task, info, input.root_task, field="agent__organization")
    if root.root_id is not None:
        raise ValueError(
            f"Task {root.pk} is part of the workflow of task {root.root_id}: share that one"
        )
    return collaboration_api.share_workflow(info, input)


@strawberry.type(description="Root query type for fetching entities in the system.")
class Query:
    collaborations: list[collaboration_types.Collaboration] = field(
        resolver=collaboration_api.collaborations,
        description="List the organization's collaborations that hold tasks here: what a guest granted one sees of rekuest (a guest: the collaborations granted to them)",
    )
    collaboration: collaboration_types.Collaboration = field(
        resolver=collaboration_api.collaboration,
        description="Get a single collaboration by its key (lok's): what was put in it here",
    )
    collaborations_stats: collaboration_types.CollaborationStats = field(
        resolver=collaboration_api.collaborations_stats,
        guests=True,
        description="How many collaborations hold tasks here (a guest: of those granted to them), and how many objects are in them",
    )
    clients: list[types.Client] = field(description="List all registered clients.")
    agents: list[types.Agent] = field(description="Retrieve all compute agents.")
    actions: list[types.Action] = field(description="List of all available actions.")
    protocols: list[types.Protocol] = field(
        description="Retrieve protocols grouping actions."
    )
    implementations: list[types.Implementation] = field(
        description="All registered implementations."
    )
    test_results: list[types.TestResult] = field(
        description="Test results associated with test cases."
    )
    test_cases: list[types.TestCase] = field(description="All test cases.")
    shortcuts: list[types.Shortcut] = field(description="List of shortcuts.")
    toolboxes: list[types.Toolbox] = field(
        description="List of toolboxes containing shortcuts."
    )
    action = field(resolver=queries.action, description="Fetch a specific action.")
    similar_actions = field(
        resolver=queries.similar_actions,
        description="Actions whose name and description mean roughly what this action's do, nearest first: the org's other actions ranked by cosine distance between their embeddings. `filters` narrows the candidates like `actions` does; `maxDistance` (0 identical, 1 unrelated) cuts the tail, otherwise the nearest `limit` come back. Empty while the action has no vector yet or embeddings are off.",
    )
    my_allowances = field(
        resolver=queries.my_allowances,
        description="Your auto list in this organization: the actions that run under your runs without asking you, newest first. With `action`, the entries for that action. An allowance of a single run is not listed.",
    )
    my_human_agent = field(
        resolver=queries.my_human_agent,
        description="Your own agent as a person (kind HUMAN), if you have one: what is given to it waits in your inbox.",
    )
    my_bookings = field(
        resolver=queries.my_bookings,
        description="Where the caller is needed: their bookings as a person from `after` (now) on, earliest first; openOnly: those still to answer.",
    )
    bookings = field(
        resolver=queries.bookings,
        description="When things are taken: the bookings that overlap [start, end), earliest first, of one thing (identifier and object), of one resource, or of all. A booking is scheduling, not enforcement; its times are its task's.",
    )
    calendar = field(
        resolver=queries.calendar,
        description="The lab calendar: planned work that overlaps [start, end), earliest first. Root tasks scheduled for a time (notBefore) or booking something; runs started at once, booking nothing, are left out. Narrowed to agents, to kinds of agent (people HUMAN, apps WEBSOCKET, server agents WEBHOOK), to tasks booking one thing (identifier, object), or to tasks that involve every one of `involving` (agents: a task runs on it, books it, names it in an arg, or depends on it). At most 62 days.",
    )
    inbox_count = field(
        resolver=queries.inbox_count,
        description="How much waits on you: open tasks in your inbox and holds you decide.",
    )
    my_tasks = field(
        resolver=queries.my_tasks,
        description="Fetch the root tasks this client created (caller-scoped).",
    )
    reusable_task_for = field(
        resolver=queries.reusable_task_for,
        description="The latest completed run of a PURE action with these exact args, or null — the replay primitive. Reuse decisions belong to the orchestrator.",
    )
    event = field(resolver=queries.event, description="Fetch a specific event.")
    implementation_at = field(
        resolver=queries.implementation_at,
        description="Find implementation at given interface.",
    )
    my_implementation_at = field(
        resolver=queries.my_implementation_at,
        description="Find your implementation at a specific interface.",
    )
    checkout = field(
        resolver=queries.checkout,
        description="Materialize the latest state for a specific agent",
    )
    checkout_agent = field(
        resolver=queries.checkout_agent,
        description="Materialize the latest states for a specific agent",
    )
    bloks: list[types.Blok] = strawberry_django.field(
        field_cls=types.blok.ListedBloksField,
        extensions=[AuthExtension(scopes=["rekuest_read"])],
        description="List of UI Blok. Leaves out the bloks a task made from its BSX to show: each goes with its task.",
    )
    resolutions: list[types.Resolution] = field(description="All resolutions.")
    materialized_bloks: list[types.MaterializedBlok] = strawberry_django.field(
        field_cls=types.blok.ListedMaterializationsField,
        extensions=[AuthExtension(scopes=["rekuest_read"])],
        description="List of UI Blok. Leaves out the materializations made for a message: each is shown in its message and reached by its id.",
    )
    modules: list[types.Module] = field(
        description="Modules registered in the caller's organization: the components and operations UI apps can render and evaluate beyond the spec's catalogs."
    )
    base_catalog = field(
        resolver=types.module.base_catalog,
        description="The built-in base catalog every definition and blok is validated against before any registered UI catalog (virtual: shipped with the server, not registered).",
    )
    states: list[types.State] = field(
        description="The states of the agents in the caller's organization."
    )
    memory_shelves: list[types.MemoryShelve] = field(description="All memory shelves.")
    memory_drawers: list[types.MemoryDrawer] = field(description="All memory drawers.")
    descriptors: list[types.StructureDescriptor] = field(
        description="The descriptors the hub's services declare for the objects of the structures they host: searchable by key and description. Hub-wide."
    )
    hosted_structures: list[types.HostedStructure] = field(
        description="The structures the hub's services host, as rows: searchable, with their descriptors. Hub-wide."
    )
    structures = field(
        resolver=types.structure.list_structures,
        description="All structures: those the org's action ports reference, and those a service of this hub hosts.",
    )
    structure_packages = field(
        resolver=types.structure.list_structure_packages,
        description="All structure packages referenced by the org's action ports (derived, not registered).",
    )
    interfaces = field(
        resolver=types.structure.list_interfaces,
        description="All interfaces referenced by the org's action ports (derived, not registered).",
    )
    tasks: list[types.Task] = field(description="All tasks.")
    schedules: list[types.Schedule] = field(
        description="All schedules in the organization."
    )
    triggers: list[types.Trigger] = field(
        description="All triggers in the organization."
    )
    signals: list[types.Signal] = field(
        description="Signals services sent about the organization's objects, for inspection."
    )
    scripts: list[types.Script] = field(
        description="The scripts the organization keeps: Python that calls actions, run by an agent."
    )
    staged_bloks: list[types.StagedBlok] = field(
        description="The drafts of bloks staged to be looked at, last changed first."
    )
    wiregrams: list[types.Wiregram] = field(
        description="The automation documents the organization imported."
    )
    firings: list[types.Firing] = field(
        description="The firing log: what became of each trigger for each signal it listened for."
    )
    resolved_implementations = field(
        resolver=queries.resolved_implementations,
        description="Fetch resolved dependencies for a resolution.",
    )
    dependency_tree = field(
        resolver=queries.dependency_tree,
        description="What assigning an implementation with these overwrites would bind, level by level, and what is unmet: a dry run of the assign's dependency resolution.",
    )

    agent: types.Agent = field(
        resolver=queries.agent,
        description="Fetch a specific agent by ID or by app, version and device_id.",
    )

    spaces: list[types.Space] = field(description="List all spaces.")
    space_by_reference = field(
        resolver=types.threed.space_by_reference,
        description="The space a blok's `room` names: where someone left each agent in it. Null until someone kept a pose there.",
    )
    space: types.Space = field(description="Fetch a specific space by ID.")
    resources: list[types.Resource] = field(
        description="Booking profiles: what can be booked (setups, things, robots, people), with when."
    )
    resource: types.Resource = field(
        description="Fetch a specific booking profile by ID."
    )
    placements: list[types.Placement] = field(description="List all placements.")
    placement: types.Placement = field(description="Fetch a specific placement by ID.")
    asset = field(
        resolver=mutations.asset,
        description="The stored asset of this reference ('sha256:...') in the caller's organization, or null if no agent has uploaded it.",
    )
    asset_policy = field(
        resolver=mutations.asset_policy,
        description="The limits each kind of asset is held to when it is added.",
    )
    bloks_for_model = field(
        resolver=mutations.bloks_for_model,
        description="The html bloks registered to decorate the model of this reference.",
    )
    bloks_for_models = field(
        resolver=mutations.bloks_for_models,
        description="The html bloks registered to decorate any of these models (each names its own in `forModel`): one request for every model a scene shows.",
    )

    sessions: list[types.Session] = field(description="List all sessions.")
    session: types.Session = field(description="Fetch a specific session by ID.")

    # Stats
    actionStats: types.ActionStats = field(
        resolver=types.action_stats,
        description="Statistics about actions and their implementations.",
    )
    taskStats: types.TaskStats = field(
        resolver=types.task_stats,
        description="Statistics about tasks and their states.",
    )
    supervisors: list[types.Supervisor] = field(
        resolver=types.supervisors,
        description="The apps that provisioned the organization's agents (e.g. 'plugin_engine'), as lok signed them into their tokens, with how many agents each (narrowed by filters, e.g. connected).",
    )
    agentStats: types.AgentStats = field(
        resolver=types.agent_stats,
        description="Statistics about agents: how many (narrowed by filters, e.g. connected or kind) and when they registered or were last seen.",
    )

    state_for = field(
        resolver=queries.state_for, description="Retrieve state for a specific context."
    )

    task_boundaries: types.TaskBoundary | None = field(
        resolver=queries.task_boundaries, description="Get task boundaries."
    )
    session_boundaries: types.SessionBoundary | None = field(
        resolver=queries.session_boundaries, description="Get session boundaries."
    )
    state_at_global_rev: list[types.Snapshot] = field(
        resolver=queries.state_at_global_rev,
        description="Get state at global revision.",
    )
    forward_events_after_rev: list[types.Patch] = field(
        resolver=queries.forward_events_after_rev,
        description="Get forward events after revision.",
    )
    patch_events_between_global_revs: list[types.Patch] = field(
        resolver=queries.patch_events_between_global_revs,
        description="Get patch events between global revisions.",
    )
    snapshots_around_rev: list[types.Snapshot] = field(
        resolver=queries.snapshots_around_rev,
        description="Get snapshots around revision.",
    )

    @field(description="Fetch a client by ID.")
    def resolution(self, info: Info, id: strawberry.ID) -> types.Resolution:
        return cast(
            types.Resolution,
            scoped_get(models.Resolution, info, id, field="organization"),
        )

    @field(description="Get a specific state by ID.")
    def state(self, info: Info, id: strawberry.ID) -> types.State:
        return cast(
            types.State, scoped_get(models.State, info, id, field="agent__organization")
        )

    structure_package = field(
        resolver=types.structure.get_structure_package,
        description="Fetch a structure package by its key (derived from port identifiers).",
    )
    interface = field(
        resolver=types.structure.get_interface,
        description="Fetch an interface by its '@package/key' identifier (derived from port identifiers).",
    )
    structure = field(
        resolver=types.structure.get_structure,
        description="Fetch a structure by its '@package/key' identifier: one a port references or a service hosts.",
    )

    @field(description="Fetch a memory shelve by ID.")
    def memory_shelve(self, info: Info, id: strawberry.ID) -> types.MemoryShelve:
        return cast(
            types.MemoryShelve,
            scoped_get(models.MemoryShelve, info, id, field="organization"),
        )

    @field(description="Fetch a memory drawer by ID.")
    def memory_drawer(self, info: Info, id: strawberry.ID) -> types.MemoryDrawer:
        return cast(
            types.MemoryDrawer,
            scoped_get(models.MemoryDrawer, info, id, field="shelve__organization"),
        )

    @field(description="Get a blok by ID.")
    def blok(self, info: Info, id: strawberry.ID) -> types.Blok:
        return cast(types.Blok, scoped_get(models.Blok, info, id, field="organization"))

    @field(description="Get a materialized blok by ID.")
    def materialized_blok(
        self, info: Info, id: strawberry.ID
    ) -> types.MaterializedBlok:
        return cast(
            types.MaterializedBlok,
            scoped_get(models.MaterializedBlok, info, id, field="blok__organization"),
        )

    @field(description="Get a module by ID.")
    def module(self, info: Info, id: strawberry.ID) -> types.Module:
        return cast(
            types.Module, scoped_get(models.Module, info, id, field="organization")
        )

    @field(description="Get toolbox by ID.")
    def toolbox(self, info: Info, id: strawberry.ID) -> types.Toolbox:
        return cast(
            types.Toolbox, scoped_get(models.Toolbox, info, id, field="organization")
        )

    @field(description="Retrieve shortcut by ID.")
    def shortcut(self, info: Info, id: strawberry.ID) -> types.Shortcut:
        return cast(
            types.Shortcut,
            scoped_get(models.Shortcut, info, id, field="toolbox__organization"),
        )

    @field(description="Fetch a dependency by ID.")
    def dependency(self, info: Info, id: strawberry.ID) -> types.Dependency:
        return cast(
            types.Dependency,
            scoped_get(
                models.Dependency,
                info,
                id,
                field="implementation__action__organization",
            ),
        )

    @field(description="Retrieve test case by ID.")
    def test_case(self, info: Info, id: strawberry.ID) -> types.TestCase:
        return cast(
            types.TestCase,
            scoped_get(models.TestCase, info, id, field="action__organization"),
        )

    @field(description="Get test result by ID.")
    def test_result(self, info: Info, id: strawberry.ID) -> types.TestResult:
        return cast(
            types.TestResult,
            scoped_get(models.TestResult, info, id, field="case__action__organization"),
        )

    @field(description="Get implementation by ID.")
    def implementation(self, info: Info, id: strawberry.ID) -> types.Implementation:
        return cast(
            types.Implementation,
            scoped_get(models.Implementation, info, id, field="action__organization"),
        )

    @field(
        description="The services of this hub: what each hosts and emits. Hub-wide; a service is not an agent."
    )
    def services(self, info: Info, name: str | None = None) -> list[types.Service]:
        services = models.Service.objects.order_by("name")
        if name is not None:
            services = services.filter(name=name)
        return cast(list[types.Service], list(services))

    @field(description="Fetch a descriptor by ID.")
    def descriptor(self, info: Info, id: strawberry.ID) -> types.StructureDescriptor:
        return cast(
            types.StructureDescriptor,
            models.Descriptor.objects.select_related("structure__service").get(pk=id),
        )

    @field(description="Fetch a hosted structure by ID.")
    def hosted_structure(self, info: Info, id: strawberry.ID) -> types.HostedStructure:
        return cast(
            types.HostedStructure,
            models.StructureDeclaration.objects.select_related("service").get(pk=id),
        )

    @field(
        description="The signals this hub's services declare they emit — what triggers can wait for. Hub-wide."
    )
    def signal_declarations(
        self,
        info: Info,
        identifier: str | None = None,
        search: Annotated[
            str | None,
            strawberry.argument(
                description="Keep signals whose identifier or description contains this text, or whose description means something close to it; ranked: an exact identifier, then a prefix, then other substring matches by trigram similarity, then by meaning"
            ),
        ] = None,
    ) -> list[types.SignalDeclaration]:
        declarations = models.SignalDeclaration.objects.select_related(
            "service"
        ).order_by("identifier", "kind")
        if identifier is not None:
            declarations = declarations.filter(identifier=identifier)
        if search is not None:
            declarations, matches = hybrid_search(
                declarations,
                "",
                search,
                Q(identifier__icontains=search) | Q(description__icontains=search),
                "identifier",
            )
            declarations = declarations.filter(matches)
        return cast(list[types.SignalDeclaration], list(declarations))

    # Not a method called `service`: federation's own `_service` field lives under that Python name.
    @field(name="service", description="Fetch a service of this hub by ID. Hub-wide.")
    def hub_service(self, info: Info, id: strawberry.ID) -> types.Service:
        return cast(types.Service, models.Service.objects.get(pk=id))

    @field(description="Fetch a firing by ID.")
    def firing(self, info: Info, id: strawberry.ID) -> types.Firing:
        return cast(
            types.Firing,
            scoped_get(models.Firing, info, id, field="signal__organization"),
        )

    @field(description="Fetch a signal by ID.")
    def signal(self, info: Info, id: strawberry.ID) -> types.Signal:
        return cast(
            types.Signal, scoped_get(models.Signal, info, id, field="organization")
        )

    @field(
        description="A dry run for a trigger not written yet: the organization's stored signals of this kind and structure whose descriptors satisfy the conditions, newest first. Fires nothing."
    )
    def matching_signals(
        self,
        info: Info,
        kind: enums.SignalKind,
        identifier: str,
        conditions: rscalars.AnyDefault | None = None,
        limit: int = 20,
    ) -> list[types.Signal]:
        from facade import triggers

        _, compiled = triggers.compile_conditions(json_value(conditions or []))
        return cast(
            list[types.Signal],
            list(
                triggers.matching_signals(
                    info.context.request.organization.id,
                    kind.value,
                    identifier,
                    [compiled],
                    limit,
                )
            ),
        )

    @field(
        description="How many of the organization's stored signals of this kind and structure satisfy the conditions: the uncapped count behind `matchingSignals`. Fires nothing."
    )
    def matching_signal_count(
        self,
        info: Info,
        kind: enums.SignalKind,
        identifier: str,
        conditions: rscalars.AnyDefault | None = None,
    ) -> int:
        from facade import triggers

        _, compiled = triggers.compile_conditions(json_value(conditions or []))
        return triggers.all_matching_signals(
            info.context.request.organization.id, kind.value, identifier, [compiled]
        ).count()

    @field(description="Fetch a script by ID.")
    def script(self, info: Info, id: strawberry.ID) -> types.Script:
        return cast(types.Script, scoped_get(models.Script, info, id))

    @field(description="Fetch one revision of a script by ID.")
    def script_revision(self, info: Info, id: strawberry.ID) -> types.ScriptRevision:
        return cast(
            types.ScriptRevision,
            scoped_get(models.ScriptRevision, info, id, field="script__organization"),
        )

    @field(description="Fetch a staged blok by ID.")
    def staged_blok(self, info: Info, id: strawberry.ID) -> types.StagedBlok:
        return cast(types.StagedBlok, scoped_get(models.StagedBlok, info, id))

    @field(description="Fetch a wiregram by ID.")
    def wiregram(self, info: Info, id: strawberry.ID) -> types.Wiregram:
        return cast(types.Wiregram, scoped_get(models.Wiregram, info, id))

    @field(description="Fetch a trigger by ID.")
    def trigger(self, info: Info, id: strawberry.ID) -> types.Trigger:
        return cast(
            types.Trigger,
            scoped_get(models.Trigger, info, id, field="caller__organization"),
        )

    @field(description="Fetch a schedule by ID.")
    def schedule(self, info: Info, id: strawberry.ID) -> types.Schedule:
        return cast(
            types.Schedule,
            scoped_get(models.Schedule, info, id, field="caller__organization"),
        )

    @field(description="Fetch task by ID.")
    def task(self, info: Info, id: strawberry.ID) -> types.Task:
        return cast(
            types.Task, scoped_get(models.Task, info, id, field="agent__organization")
        )


@strawberry.type(
    description="Root mutation type for executing write operations on the API."
)
class Mutation:
    """Writes. None is open to a guest of the organization (none opts in with ``allow_scoped``):
    a guest reads the tasks shared with them, and runs, cancels or answers nothing."""

    add_to_collaboration = mutation(
        scope="rekuest_share",
        resolver=collaboration_api.add_to_collaboration,
        description="Put a task in a collaboration (lok's, by its key), with what it needs to be seen: the action it ran, the tasks it caused as they are now, and the bloks it asked or informed with. Its events and logs are in with it, live. The collaboration's row here is made the first time something is put in",
    )
    add_many_to_collaboration = mutation(
        scope="rekuest_share",
        resolver=collaboration_api.add_many_to_collaboration,
        description="Put several tasks in a collaboration (by its key) at once, each with what it needs to be seen: all of them, or none",
    )
    share_workflow = mutation(
        scope="rekuest_share",
        resolver=share_workflow,
        description="Put a workflow (a root task of the organization: one someone started, or a schedule or trigger did) in a collaboration, as it is now: the root and every task it caused, with their actions, events and logs. Tasks it causes later are not; `dryRun` only says what would be put in",
    )
    remove_from_collaboration = mutation(
        scope="rekuest_share",
        resolver=collaboration_api.remove_from_collaboration,
        description="Take a task out of a collaboration, with what it brought that nothing else there needs",
    )
    delete_collaboration = mutation(
        scope="rekuest_share",
        resolver=collaboration_api.delete_collaboration,
        description="Take everything rekuest put in a collaboration (by its key) out of it: whoever was granted it sees nothing of it here any more. lok's collaboration, and its grants, stay",
    )

    create_higher_order_implementation = mutation(
        scope="rekuest_agent",
        resolver=mutations.create_higher_order_implementation,
        description="Deploy a higher-order implementation: a wrapper onto the agent of the implementation it wraps, linked to it.",
    )
    bounce = mutation(
        scope="rekuest_root_call",
        resolver=mutations.bounce,
        description="Bounce an agent so it reconnects.",
    )
    kick = mutation(
        scope="rekuest_root_call",
        resolver=mutations.kick,
        description="Kick an agent to force disconnect. It will fail and not reconnect.",
    )
    assign = mutation(
        scope="rekuest_root_call",
        resolver=mutations.assign,
        description="Assign a task to an agent.",
    )
    cancel = mutation(
        scope="rekuest_root_call",
        resolver=mutations.cancel,
        description="Cancel an active task.",
    )
    pause = mutation(
        scope="rekuest_root_call",
        resolver=mutations.pause,
        description="Pause an ongoing task.",
    )
    resume = mutation(
        scope="rekuest_root_call",
        resolver=mutations.resume,
        description="Resume a paused task.",
    )
    inquire = mutation(
        scope="rekuest_root_call",
        resolver=mutations.inquire,
        description="Ask the agent of a task you assigned whether it is still on it. It answers at once, from memory; nothing is done to the task and nothing is tried again. One answer has a consequence: an agent that does not know a task it was given has lost it, and the task ends LOST. While the agent is away, or has not acknowledged the assign yet, the server answers with what it knows.",
    )
    decide = mutation(
        scope="rekuest_root_call",
        resolver=mutations.decide,
        description="Answer a held task. A child an agent asked for runs once approved, or ends DENIED without running; a task that holds itself carries on with the decision. Only the user the task runs for may decide, and never from the client of the agent that asked. With `remember`, the approval of a child is kept as an allowance on their auto list.",
    )
    reschedule = mutation(
        scope="rekuest_root_call",
        resolver=mutations.reschedule,
        description="Move a scheduled task that has not been dispatched yet. Its caller may, and a coordinator (rekuest_coordinator) for anyone's.",
    )
    reassign = mutation(
        scope="rekuest_root_call",
        resolver=mutations.reassign,
        description="Give a scheduled task that has not been dispatched yet to another agent, checked as an assign to that agent would be. Its caller may, and a coordinator (rekuest_coordinator) for anyone's.",
    )
    add_task_trigger = mutation(
        scope="rekuest_root_call",
        resolver=mutations.add_task_trigger,
        description="Add a trigger to a task that is not done: what a signal about its argument or booked thing does to it. Its caller may, and a coordinator (rekuest_coordinator) for anyone's.",
    )
    remove_task_trigger = mutation(
        scope="rekuest_root_call",
        resolver=mutations.remove_task_trigger,
        description="Remove a task's trigger. Its caller may, and a coordinator for anyone's.",
    )
    ensure_human_agent = mutation(
        scope="rekuest_root_call",
        resolver=mutations.ensure_human_agent,
        description="Your own agent as a person (kind HUMAN), created if missing: work given to it waits in your inbox. It comes with review and to-do.",
    )
    do_it_myself = mutation(
        scope="rekuest_root_call",
        resolver=mutations.do_it_myself,
        description="Take on what a dependency asks for yourself: your human agent implements it, and can be pinned to it. Refused when the dependency must not be done by hand, reads an agent's state, or does not describe its actions in full.",
    )
    take_over = mutation(
        scope="rekuest_root_call",
        resolver=mutations.take_over,
        description="Do a held move of your run yourself instead of the robot it waits for: it goes to your inbox, and the workflow carries on when you complete it. With `restOfRun`, you are that dependency until the run ends. Refused as `doItMyself` is.",
    )
    settle_move = mutation(
        scope="rekuest_root_call",
        resolver=mutations.settle_move,
        description="Say where the thing of a move that failed halfway is now (a HELD event of kind `move`): in the target, back where it came from (its robot tries again), or neither (the move fails). For the user whose run it is, and coordinators.",
    )
    break_lock = mutation(
        scope="rekuest_root_call",
        resolver=mutations.break_lock,
        description="Stop the task that has a lock it asked for (of a thing, a slot, an agent), so that the lock goes once it ended. Where its agent never said that it stopped, only with `confirmed`. For the user whose run it is, and coordinators. Returns the task.",
    )
    forget_by_hand = mutation(
        scope="rekuest_root_call",
        resolver=mutations.forget_by_hand,
        description="Drop something you took on by hand. Review and to-do stay.",
    )
    start_human_task = mutation(
        scope="rekuest_root_call",
        resolver=mutations.start_human_task,
        description="Say you are on a task in your inbox.",
    )
    human_task_token = mutation(
        scope="rekuest_root_call",
        resolver=mutations.human_task_token,
        description="A token for a task in your inbox, to send to a service (mikro) as `rekuest-task` while doing it: what you make there records the task. Bound to the app you call from; short-lived; null when the task gets none.",
    )
    complete_human_task = mutation(
        scope="rekuest_root_call",
        resolver=mutations.complete_human_task,
        description="Finish a task in your inbox with the action's returns, checked against its return ports.",
    )
    decline_human_task = mutation(
        scope="rekuest_root_call",
        resolver=mutations.decline_human_task,
        description="Turn down a task in your inbox: it fails with your reason.",
    )
    allow_action = mutation(
        scope="rekuest_root_call",
        resolver=mutations.allow_action,
        description="Put an action on your auto list: under your runs an agent that asks for it gets it without a hold. Optionally only when one action asks. Yours alone: it changes nothing for anyone else.",
    )
    revoke_allowance = mutation(
        scope="rekuest_root_call",
        resolver=mutations.revoke_allowance,
        description="Take an allowance off your auto list: the action is asked for again.",
    )
    collect = mutation(
        scope="rekuest_agent",
        resolver=mutations.collect,
        description="Collect results from a task.",
    )
    interrupt = mutation(
        scope="rekuest_root_call",
        resolver=mutations.interrupt,
        description="Interrupt the execution of a task.",
    )
    cancel_agent_tasks = mutation(
        scope="rekuest_root_call",
        resolver=mutations.cancel_agent_tasks,
        description="Cancel every unfinished task of an agent. Only its owner or an organization admin may. Returns the tasks asked to cancel.",
    )
    interrupt_agent_tasks = mutation(
        scope="rekuest_root_call",
        resolver=mutations.interrupt_agent_tasks,
        description="Interrupt every unfinished task of an agent and their descendants. Only its owner or an organization admin may. Returns the tasks asked to interrupt.",
    )
    create_trigger = automation(
        resolver=mutations.create_trigger,
        description="Create a trigger: run an action when a service signals a matching object.",
    )
    update_trigger = automation(
        resolver=mutations.update_trigger, description="Change a trigger."
    )
    delete_trigger = automation(
        resolver=mutations.delete_trigger,
        description="Delete a trigger; its runs are kept.",
    )
    fire_trigger = automation(
        resolver=mutations.fire_trigger,
        description="Fire a trigger on a stored signal by hand (a replay). The run is created whether or not the signal satisfies the trigger, and logged as a firing of its own.",
    )
    create_script = mutation(
        scope="rekuest_write",
        resolver=mutations.create_script,
        description="Keep a script: Python that calls actions, with what it takes, returns and needs. Nothing is run.",
    )
    revise_script = mutation(
        scope="rekuest_write",
        resolver=mutations.revise_script,
        description="Write a script's next revision, whole, on top of the head it was made from: refused when the script changed since. Content equal to the head's writes nothing.",
    )
    update_script = mutation(
        scope="rekuest_write",
        resolver=mutations.update_script,
        description="Rename a script, or say anew what it is for.",
    )
    delete_script = mutation(
        scope="rekuest_write",
        resolver=mutations.delete_script,
        description="Delete a script and all its revisions.",
    )
    stage_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.stage_blok,
        description="Keep a draft of a blok and the picture of it, in place of the caller's draft of the same name. The picture before it is deleted. Nothing is checked, and no blok is made.",
    )
    delete_staged_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.delete_staged_blok,
        description="Delete a staged blok and its picture.",
    )
    import_wiregram = automation(
        resolver=mutations.import_wiregram,
        description="Import a wiregram: one document of schedules and triggers. All or nothing; importing the same key again updates what it created and removes what it no longer lists.",
    )
    delete_wiregram = automation(
        resolver=mutations.delete_wiregram,
        description="Delete a wiregram and the rules it owns.",
    )
    export_wiregram = read_mutation(
        resolver=mutations.export_wiregram,
        description="Write existing schedules and triggers down as a wiregram document, to import elsewhere. Changes nothing.",
    )
    create_schedule = automation(
        resolver=mutations.create_schedule,
        description="Create a recurring assignment of an action. Its next run is planned immediately.",
    )
    update_schedule = automation(
        resolver=mutations.update_schedule,
        description="Change a schedule; a waiting run is re-planned.",
    )
    delete_schedule = automation(
        resolver=mutations.delete_schedule,
        description="Delete a schedule. Its waiting run is cancelled; history is kept.",
    )
    trigger_schedule = automation(
        resolver=mutations.trigger_schedule,
        description="Run a schedule now: its waiting run is moved to now. Refused while a run is executing.",
    )
    block = mutation(
        scope="rekuest_automate",
        resolver=mutations.block,
        description="Block an agent from connecting.",
    )
    unblock = mutation(
        scope="rekuest_automate",
        resolver=mutations.unblock,
        description="Unblock a previously blocked agent.",
    )
    delete_implementation = mutation(
        scope="rekuest_agent",
        resolver=mutations.delete_implementation,
        description="Delete a registered implementation.",
    )
    ensure_agent = mutation(
        scope="rekuest_agent",
        resolver=mutations.ensure_agent,
        description="Ensure agent record exists or is up to date.",
    )
    create_test_case = mutation(
        scope="rekuest_write",
        resolver=mutations.create_test_case,
        description="Create a new test case.",
    )
    create_test_result = mutation(
        scope="rekuest_write",
        resolver=mutations.create_test_result,
        description="Create a test result record.",
    )
    shelve_in_memory_drawer = mutation(
        scope="rekuest_agent",
        resolver=mutations.shelve_in_memory_drawer,
        description="Shelve data into a memory drawer.",
    )
    unshelve_memory_drawer = mutation(
        scope="rekuest_agent",
        resolver=mutations.unshelve_memory_drawer,
        description="Unshelve data from a memory drawer.",
    )
    create_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.create_blok,
        description="Create a user interface panel.",
    )
    materialize_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.materialize_blok,
        description="Materialize a UI blok: bind it to the agents it runs on.",
    )
    pin_agent = mutation(
        scope="rekuest_agent",
        resolver=mutations.pin_agent,
        description="Pin an agent to the user.",
    )
    delete_agent = mutation(
        scope="rekuest_agent",
        resolver=mutations.delete_agent,
        description="Delete an agent record.",
    )
    update_agent = mutation(
        scope="rekuest_agent",
        resolver=mutations.update_agent,
        description="Update properties of an agent such as its name.",
    )
    create_shortcut = mutation(
        scope="rekuest_write",
        resolver=mutations.create_shortcut,
        description="Create a shortcut to an action.",
    )
    delete_shortcut = mutation(
        scope="rekuest_write",
        resolver=mutations.delete_shortcut,
        description="Delete a shortcut.",
    )
    bind_shortcut = mutation(
        scope="rekuest_write",
        roles=[ADMIN],
        resolver=mutations.bind_shortcut,
        description="Pin a shortcut for users, in one app or in every app. They cannot unpin it.",
    )
    unbind_shortcut = mutation(
        scope="rekuest_write",
        roles=[ADMIN],
        resolver=mutations.unbind_shortcut,
        description="Remove a shortcut's binding to a user.",
    )
    cleanup_actions = mutation(
        scope="rekuest_agent",
        resolver=mutations.cleanup_actions,
        description="Delete unreferenced actions from the system.",
    )
    auto_resolve = mutation(
        scope="rekuest_agent",
        resolver=mutations.auto_resolve,
        description="Automatically resolve dependencies for an implementation.",
    )

    # Datalayer. These use the local wrappers, not ``kante.django_mutation``: the latter is plain
    # ``strawberry_django.mutation`` and so skips ``AuthExtension``, which left these as the only
    # mutations in the schema carrying no @auth directive.
    request_media_upload = upload_mutation(
        description="Upload media and return a URL for access",
        resolver=datalayer_mutations.request_media_upload,
    )
    finish_media_upload = upload_mutation(
        description="Finalize a media upload after the client has written the object",
        resolver=datalayer_mutations.finish_media_upload,
    )
    refresh_media_upload = upload_mutation(
        description="Reissue upload credentials for a media upload still in flight, to the same key, so a write that outlives its credentials carries on. Only the uploader may, never for a finished store, and never past the upload's time limit",
        resolver=datalayer_mutations.refresh_media_upload,
    )
    request_media_access = read_mutation(
        description="Request temporary S3 read credentials for a media file",
        resolver=datalayer_mutations.request_media_access,
    )

    # Blok
    delete_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.delete_blok,
        description="Delete a blok by ID.",
    )
    fork_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.fork_blok,
        description="Copy a blok an app provides into a custom blok, to edit it or bind other agents to it. The copy lives on whatever the providing agents do.",
    )
    remix_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.remix_blok,
        description="Remix agents' own bloks (panels, or scenes) into one custom blok that draws them together, side by side in a grid for panels, and install it on their agents. The custom blok remembers what it was remixed from.",
    )
    update_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.update_blok,
        description="Update properties of a blok such as its name, description, components, module, or dependencies.",
    )
    edit_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.edit_blok,
        description="Edit a blok as one new revision on top of the head the editor read: on the blok itself (an editor of the blok), or through a materialization, with its bindings there (an assistant beside it). A provided blok is forked first. With dryRun, every check runs and nothing is kept.",
    )
    revert_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.revert_blok,
        description="Make an earlier revision's content a custom blok's head again, as a new revision.",
    )
    delete_materialized_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.delete_materialized_blok,
        description="Delete a materialized blok by ID.",
    )
    update_materialized_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.update_materialized_blok,
        description="Update properties of a materialized blok such as its agent mappings.",
    )
    pin_materialized_blok_revision = mutation(
        scope="rekuest_write",
        resolver=mutations.pin_materialized_blok_revision,
        description="Keep a materialization at one revision of its blok, or let it follow the head again.",
    )
    pin_materialized_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.pin_materialized_blok,
        description="Pin a materialization of any kind for the caller, or unpin it.",
    )
    pin_blok = mutation(
        scope="rekuest_write",
        resolver=mutations.pin_blok,
        description="Pin a blok of any kind for the caller, or unpin it.",
    )
    register_module = mutation(
        scope="rekuest_agent",
        resolver=mutations.register_module,
        description="Register a module: the components and operations a UI app can render and evaluate beyond the spec's catalogs, and the catalogs it implements whole (upsert by name in the caller's organization). Bloks (`module`) and definitions (`catalogs`) that name it are validated against it.",
    )
    # Implement Agent
    implement_agent = mutation(
        scope="rekuest_agent",
        resolver=mutations.implement_agent,
        description="Implement an agent with given states and implementations. This is used to set up an agent with its initial configuration and capabilities.",
    )

    # Assets
    request_asset_upload = mutation(
        scope="rekuest_agent",
        resolver=mutations.request_asset_upload,
        description="A media upload grant for one asset. Issued for a file the caller's own agent declares (it registered with it), or, to an admin, for a file an agent of the organization names a source for; and only if its size passes the policy.",
    )
    create_asset = mutation(
        scope="rekuest_agent",
        resolver=mutations.create_asset,
        description="Verify an asset uploaded with a grant from `requestAssetUpload` (its hash and the rules of its kind) and record it. Returns the existing asset if the hash is stored already; a refusal carries its code in `extensions.code` and deletes the upload.",
    )

    # Resource

    create_resource = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.create_resource,
        description="Make an agent bookable: a booking profile (capacity, hours). Linked to what it is in another service (@mikro/setup), it takes that thing's bookings. People and things get one on their first booking. Coordinators only (rekuest_coordinator).",
    )
    update_resource = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.update_resource,
        description="Change a booking profile: its capacity, hours or link. Coordinators only.",
    )
    delete_resource = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.delete_resource,
        description="Make an agent unbookable again. Its bookings stay, of the thing they name. Coordinators only.",
    )
    block_resource = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.block_resource,
        description="Close a booking profile for a span (repairs, holidays): bookings in it are flagged, and takt schedules around it. Coordinators only.",
    )
    unblock_resource = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.unblock_resource,
        description="Reopen a span closed here. Coordinators only.",
    )
    create_thing = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.create_thing,
        description="Make a thing: an agent of kind THING that never acts (a holder, a bench), booked and placed like any agent; its builtin `place` says where it is. fromDesign remembers the design it was made from. Coordinators only.",
    )
    update_thing = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.update_thing,
        description="Rename a thing, or change its label, description or model. Coordinators only.",
    )
    create_slot = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.create_slot,
        description="A slot of a room (a bench position) or of a thing (a rack's 3); replaces one of that name. An app's agents declare theirs. Coordinators only.",
    )
    delete_slot = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.delete_slot,
        description="Forget a room's or a thing's slot. What was in it keeps its pose. Coordinators only.",
    )
    teach_route = mutation(
        scope="rekuest_write",
        resolver=mutations.teach_route,
        description="Record what a mover was taught: it carries things from one slot to another. Its app calls it after teaching; teaching again replaces it.",
    )
    forget_route = mutation(
        scope="rekuest_write",
        resolver=mutations.forget_route,
        description="Forget a taught route.",
    )
    answer_booking = mutation(
        scope="rekuest_write",
        resolver=mutations.answer_booking,
        description="Accept or decline being booked, as the person booked. Advisory: the task runs at its time either way, unless the booking must be confirmed.",
    )
    set_busy = mutation(
        scope="rekuest_write",
        resolver=mutations.set_busy,
        description="Replace the caller's busy spans from one feed inside [start, end): times they are busy in their own calendar, pushed by an app acting for them. Start and end only; others see busy.",
    )

    # Space

    create_space = mutation(
        scope="rekuest_write",
        roles=[COORDINATOR],
        resolver=mutations.create_space,
        description="Make a room: a name, and the reference a blok's `room` finds it by (made from the name when left out). Empty until something is placed in it. Coordinators only.",
    )
    save_placement = mutation(
        scope="rekuest_write",
        resolver=mutations.save_placement,
        description="Keep where an agent stands in a space (a room), for everyone: the space a blok's `room` names, made when none has it yet.",
    )
    set_range = mutation(
        scope="rekuest_write",
        resolver=mutations.set_range,
        description="Say where a movable agent's body may go from where it is placed (a free-driving robot's part of the room), or clear it.",
    )
    reset_placement = mutation(
        scope="rekuest_write",
        resolver=mutations.reset_placement,
        description="Forget where an agent was left in a space, so the blok that places it decides again.",
    )


@strawberry.type(
    description="Root subscription type for real-time event streams from the system."
)
class Subscription:
    mytasks = subscription(
        resolver=subscriptions.mytasks,
        session_topic="tasks:mine",
        description="Subscribe to root tasks created by this client (caller-scoped).",
    )
    tasks = subscription(
        resolver=subscriptions.tasks,
        session_topic="tasks:org",
        description="Subscribe to root task changes across the whole organization.",
    )
    agents = subscription(
        resolver=subscriptions.agents,
        session_topic="agents:org",
        description="Subscribe to updates on agent connections and statuses.",
    )
    assets = subscription(
        resolver=subscriptions.assets,
        description="The organization's assets as they are stored (only those of `refs`, if given): an agent's declared asset becomes available the moment one with its ref arrives.",
    )
    signals = subscription(
        resolver=subscriptions.signals,
        description="Subscribe to the signals services send about the organization's objects: one arrived, or triggers were matched against it.",
    )
    schedules = subscription(
        resolver=subscriptions.schedules,
        description="Subscribe to the organization's schedules being created, changed (by a user or by their runs) or deleted.",
    )
    triggers = subscription(
        resolver=subscriptions.triggers,
        description="Subscribe to the organization's triggers being created, changed (by a user or by their firings) or deleted.",
    )
    implementation_change = subscription(
        resolver=subscriptions.implementation_change,
        description="Subscribe to changes in implementations.",
    )
    implementations = subscription(
        resolver=subscriptions.implementations,
        description="Subscribe to creation or updates of implementations.",
    )
    state_update_events = subscription(
        resolver=subscriptions.state_update_events,
        session_topic="state:<agent>/<interface>",
        description="Subscribe to updates of state values and patches.",
    )
    watch_state = subscription(
        resolver=subscriptions.watch_state,
        session_topic="state:<agent>/<interface>",
        description="Watch a state: yields the current snapshot then streams patches.",
    )
    watch_agent = subscription(
        resolver=subscriptions.watch_agent,
        session_topic="states:<agent>",
        description="Watch an agent: yields snapshots for all states then streams patches.",
    )
    child_tasks = subscription(
        resolver=subscriptions.child_tasks,
        session_topic="children:<task>",
        description="Subscribe to all descendant task changes of a task.",
    )
    agent_tasks = subscription(
        resolver=subscriptions.agent_tasks,
        session_topic="agent:<agent>/tasks",
        description="Subscribe to task create/update for a specific agent.",
    )
    latest_task = subscription(
        resolver=subscriptions.latest_task,
        session_topic="latest:<agent>/<interface>",
        description="The task an agent's action last ran as, whoever started it, kept current. Yields a `LatestTaskSnapshot` first, then that task's events (`TaskEventChange`: progress, results, its end) and, as a `TaskChange`, every task of the action that starts or ends: a started one with a higher id is the latest from then on. A snapshot without an implementation means the agent offers no action under that interface, and nothing follows.",
    )
    task_events = subscription(
        resolver=subscriptions.task_events,
        session_topic="task:<task>",
        description="One task's events, whoever started it: those already recorded (all, or those newer than `after`), oldest first, then each new one as it is recorded, logs included. Replaces polling a task's event history.",
    )


class Schema(QuietErrorsSchema, kante.Schema):
    """kante.Schema, logging expected resolver errors as one line and bugs with a traceback (see logs.py)."""


#: ``annotate_schema`` (below) tells authentikate the catch-alls only where the image names its
#: contract (``ARKITEKT_SERVICE``), so rekuest says them itself, for every process (tests included):
#: ``rekuest_all`` passes every scope check, ``rekuest_admin`` every role check.
declare_catch_alls(scope=ALL, role=ADMIN)

schema = Schema(
    query=Query,
    subscription=Subscription,
    mutation=Mutation,
    extensions=[
        TelemetryExtension,
        DjangoOptimizerExtension,
        AuthentikateExtension,
        # A guest of the organization is handed only what is in their collaborations: after
        # authentikate's extension, which reads the token.
        CollaborationGate,
    ],
    schema_directives=[unionElementOf],
    types=interface_types + input_union_types,
    config=StrawberryConfig(
        scalar_map={
            **dscalar_map,
            **rscalar_map,
            **fscalar_map,
            **escalar_map,
        },
    ),
    # We really need to register
    # all the types here, otherwise the schema will not be able to resolve them
    # and will throw a cryptic error
)

# Which structure each type is (`@identified`), and, behind the gate, that rekuest lets guests in.
annotate_schema(schema, rekuest_service)
