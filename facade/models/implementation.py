from typing import TYPE_CHECKING

from authentikate.models import Organization
from django.contrib.auth import get_user_model
from django.db import models
from django.db.models.functions import Now
from django_choices_field import TextChoicesField

from facade import enums
from rekuest_core.inputs.models import (
    ActionDependencyInputModel,
    StateDependencyInputModel,
)

if TYPE_CHECKING:
    from facade.models.task import Task


class Dependency(models.Model):
    """A Dependency

    Dependencies are predeclared dependencies for functions
    that will only ever rely on a specific set of functionality

    Functions that declare dependencies CANNOT dynamically
    reserve new functionality.


    """

    # Declared for the type checker: Django adds a foreign key's id column without
    # saying so in a way it can read.
    implementation_id: int

    implementation = models.ForeignKey(
        "Implementation",
        on_delete=models.CASCADE,
        help_text="The implementation that has this dependency",
        related_name="dependencies",
    )
    key = models.CharField(
        max_length=2000,
        help_text="A reference for this dependency",
    )
    action_demands = models.JSONField(
        default=list,
        help_text="The action demands this dependency has to meet",
        db_default=[],
    )
    state_demands = models.JSONField(
        default=list,
        help_text="The state demands this dependency has to meet",
        db_default=[],
    )
    auto_resolvable = models.BooleanField(
        default=False,
        help_text="If this dependency is auto resolvable, the system will try to automatically bind any agent that the user can assign to this dependency. If False, the user will have to manually bind an agent to this dependency before it can be used.",
        db_default=False,
    )
    app_filter = models.CharField(
        max_length=2000,
        null=True,
        blank=True,
        help_text="If set, only Agents of this app will be able to be assigned to this dependency.",
    )
    version_filter = models.CharField(
        max_length=100,
        null=True,
        blank=True,
        help_text="If set, only Agents of this version will be able to be assigned to this dependency",
    )

    optional = models.BooleanField(
        default=False, help_text="Is this dependency optional", db_default=False
    )
    manual = models.BooleanField(
        default=True,
        db_default=True,
        help_text='Whether a person may do it instead of an agent ("Do it myself")',
    )
    description = models.TextField(
        null=True, blank=True, help_text="A description for this dependency"
    )
    thing = models.JSONField(
        null=True,
        blank=True,
        help_text="A thing (kind THING) is depended on: its design {label, model, source}, shown when binding; never matched",
    )
    slots = models.JSONField(
        null=True,
        blank=True,
        help_text="Slots the bound agent must have (RFC-2): [{name, extent?, family}]; a family is named 'rack' and matches 'rack[0]', 'rack[1]', …",
    )
    locks = models.JSONField(
        null=True,
        blank=True,
        help_text="Locks of the bound agent a run may take (RFC-2, Part 6c): their keys",
    )
    created_at = models.DateTimeField(
        auto_created=True, auto_now_add=True, db_default=Now()
    )
    min_viable_instances = models.IntegerField(
        null=True,
        help_text="The minimal viable instance count for this dependency",
    )
    max_viable_instances = models.IntegerField(
        null=True,
        help_text="The maximal viable instance count for this dependency",
    )

    prefered_instances = models.IntegerField(
        null=True,
        help_text="The prefered instance count for this dependency",
    )

    def get_action_dependencies(self) -> list[ActionDependencyInputModel]:
        return [ActionDependencyInputModel(**demand) for demand in self.action_demands]

    def get_state_dependencies(self) -> list[StateDependencyInputModel]:
        return [StateDependencyInputModel(**demand) for demand in self.state_demands]


class Resolution(models.Model):
    resolved_at = models.DateTimeField(
        auto_created=True, auto_now_add=True, db_default=Now()
    )
    # Preset Logic
    name = models.CharField(
        max_length=200,
        null=True,
        blank=True,
        help_text="If set, this is a named preset (e.g. 'Standard Zeiss Config')",
    )

    implementation = models.ForeignKey(
        "Implementation",
        on_delete=models.CASCADE,
        related_name="resolutions",
        help_text="The specific Implementation that this tree is configuring dependencies for.",
    )
    creator = models.ForeignKey(
        get_user_model(),
        on_delete=models.CASCADE,
        related_name="created_resolutions",
        help_text="The user that created this Resolution",
    )
    organization = models.ForeignKey(
        Organization,
        on_delete=models.CASCADE,
        related_name="resolutions",
        help_text="The organization this Resolution belongs to",
    )


class ResolvedDependency(models.Model):
    # The Parent Scope

    resolution = models.ForeignKey(
        Resolution,
        on_delete=models.CASCADE,
        related_name="resolved_dependencies",
        help_text="The resolution scope this choice belongs to",
    )
    dependency = models.ForeignKey(
        Dependency,
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        help_text="The dependency this choice is fulfilling",
    )

    # The Requirement & The Choice
    key = models.CharField(max_length=2000)  # Matches Dependency.key
    resolution_key = models.CharField(
        max_length=2000,
        null=True,
        blank=True,
        help_text="An optional key to identify this resolution in the context of its parent resolution",
    )
    implementation = models.ForeignKey(
        "Implementation",
        on_delete=models.PROTECT,  # Don't delete history if a tool is removed
        help_text="The tool chosen to fulfill the dependency",
    )

    # The Recursive Link (The Sub-Tree)
    # If the chosen implementation has dependencies itself, this is where they are configured and stored
    down_stream_resolution = models.ForeignKey(
        Resolution,
        on_delete=models.CASCADE,
        null=True,
        blank=True,
        related_name="upstream_dependencies",
        help_text="The configuration tree for THIS implementation's dependencies",
    )


class Implementation(models.Model):
    """A Implementation is a conceptual implementation of A Action. It represents its implementation as well as its performance"""

    # Declared for the type checker: Django adds these (a foreign key's id column, a
    # reverse relation's manager) without saying so in a way it can read.
    agent_id: int
    action_id: int
    dependencies: "models.Manager[Dependency]"
    tasks: "models.Manager[Task]"

    interface = models.CharField(
        max_length=1000, help_text="Interface (think Function)"
    )
    action = models.ForeignKey(
        "Action",
        on_delete=models.CASCADE,
        help_text="The action this implementation is implementatig",
        related_name="implementations",
    )
    agent = models.ForeignKey(
        "Agent",
        on_delete=models.CASCADE,
        help_text="The associated agent for this Implementation",
        related_name="implementations",
    )
    higher_order_for = models.ForeignKey(
        "self",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="lower_order_implementations",
        help_text="If this implementation is a higher order implementation, this field links to the lower order implementation it is wrapping (the implementation will actually get the params, the implementation and the args of this)",
    )
    higher_order_config = models.JSONField(
        default=dict,
        blank=True,
        help_text=(
            "Projection config for a higher-order implementation (only meaningful when "
            "``higher_order_for`` is set). Describes how this wrapper's bound params + caller args + "
            "caller dependencies are remapped onto the wrapped (lower) implementation, and how the "
            "lower implementation's returns are unfolded back. Keys: ``bound`` (dict spread as the "
            "lower impl's named args), ``args_key`` (the lower arg port the remaining caller args are "
            "packed under), ``arg_map`` (explicit per-port arg remap), ``dependency_map`` (lower dep "
            "key -> source), ``return_map`` (lower return key -> wrapper return key)."
        ),
        db_default={},
    )
    params = models.JSONField(
        default=dict, help_text="Params for this Implementation", db_default={}
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())
    diagnostics = models.JSONField(
        default=list,
        help_text="Non-fatal registration findings (rekuest_core Diagnostic), e.g. validator/effect calls naming operations that neither the base catalog nor the definition's catalog provides. Replaced on every registration.",
        db_default=[],
    )
    manipulates = models.ManyToManyField(
        "State",
        help_text="Which states does this implementation manipulate?",
        related_name="manipulated_by",
    )
    required_locks = models.ManyToManyField(
        "Lock",
        related_name="required_by",
        blank=True,
        help_text="The agent's locks this implementation takes while it runs (declared as its `locks`).",
    )
    needs_token = models.BooleanField(
        default=True,
        help_text="Whether Rekuest mints a signed provenance token when this implementation is assigned. Default true (provenance-by-default); false skips minting for trivial/internal tasks.",
        db_default=True,
    )
    provenance_audience = models.JSONField(
        null=True,
        blank=True,
        help_text="Optional declared audience (list of downstream service names) for the provenance token's `aud`. If null, the audience is derived at dispatch from the structures the assignment acts on.",
    )
    effects = TextChoicesField(  # pyright: ignore[reportCallIssue]  django-choices-field's stub predates db_default
        choices_enum=enums.EffectsChoices,  # pyright: ignore[reportCallIssue]  django-choices-field's stub predates db_default
        default=enums.EffectsChoices.UNKNOWN.value,
        help_text="What running this implementation again would do to the world. Informational: shown to whoever decides about a lost task.",
        db_default="UNKNOWN",
    )
    execution = TextChoicesField(  # pyright: ignore[reportCallIssue]  django-choices-field's stub predates db_default
        choices_enum=enums.ExecutionChoices,  # pyright: ignore[reportCallIssue]  django-choices-field's stub predates db_default
        default=enums.ExecutionChoices.PLAIN.value,
        help_text="How this implementation runs: a WORKFLOW may call other actions and is resumed from its journal when its agent dies.",
        db_default="PLAIN",
    )
    code_hash = models.CharField(
        max_length=128,
        null=True,
        blank=True,
        help_text="A hash of the implementation's code. A workflow is only resumed by an implementation with the same hash.",
    )
    place_requires = models.JSONField(
        null=True,
        blank=True,
        help_text="Where its dependencies must be before it runs (RFC-2): [{kind: AT|FILLED, thing?, owner, slot, label?}], owner a dependency key or 'self'. Unmet holds it",
    )
    routes = models.JSONField(
        null=True,
        blank=True,
        help_text="The routes it moves things along (RFC-2): [{key, mover, source, target, multi}], over its dependency keys ('opentrons.sample', 'opentrons.rack[*]'). Bound when used; shown as a forecast",
    )
    teaches = models.JSONField(
        null=True,
        blank=True,
        help_text="Set: it teaches its agent a route (RFC-2): {port, requires}. Its Teaching argument names the two slots; recorded when its task completes",
    )
    estimated_runtime = models.JSONField(
        null=True,
        blank=True,
        help_text="A formula for how long this implementation runs, in seconds: a pure blok call and the text it was written as, and optionally a richer one for the form.",
    )
    estimated_runtime_path = models.TextField(
        null=True,
        blank=True,
        help_text="`estimated_runtime` compiled to a PostgreSQL JSONPath over the object and $agent: what the action query filters and sorts by.",
    )
    estimated_runtime_port = models.CharField(
        max_length=1000,
        null=True,
        blank=True,
        help_text="The key of the one structure argument `estimated_runtime` reads, if any: it applies to objects of that argument's identifier.",
    )
    logo = models.ForeignKey(
        "Blok",
        on_delete=models.SET_NULL,
        null=True,
        blank=True,
        related_name="drawn_implementations",
        help_text='The agent\'s action logo blok (`<Blok kind="action" context="logo">`) that draws this implementation\'s action, if it declared one.',
    )
    dynamic_asks = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Whether a task may ask through a blok made at ask time, or any blok of the organization, besides its declared asks. Also needs the agent's `rekuest_dynamic_ask` scope.",
    )
    dynamic_calls = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Whether a task may call actions it found at run time, not only its declared dependencies. Also needs the agent's `rekuest_dynamic_call` scope.",
    )
    dynamic_informs = models.BooleanField(
        default=False,
        db_default=False,
        help_text="Whether a task may show a blok made at inform time, or any blok of the organization. Also needs the agent's `rekuest_dynamic_inform` scope.",
    )

    class Meta:
        permissions = [("providable", "Can provide this implementation")]
        constraints = [
            models.UniqueConstraint(
                fields=["interface", "agent"],
                name="A implementation has unique reachable versions for every action it trys to implement",
            ),
            models.UniqueConstraint(
                fields=["action", "agent"],
                name="An Agent can only have one implementation for the same Action",
            ),
        ]

    def __str__(self) -> str:
        return f"{self.action} implemented by {self.agent}"


class InteractionRole(models.TextChoices):
    """Whether a task holds on a declared blok until a person answers, or shows it and goes on."""

    ASK = "ASK", "Ask"
    INFORM = "INFORM", "Inform"


class ImplementationFit(models.Model):
    """What an implementation can handle of one structure argument: a formula over the object's
    descriptors and its agent's hardware. takt writes these at registration."""

    implementation = models.ForeignKey(
        Implementation,
        on_delete=models.CASCADE,
        related_name="fits",
        help_text="The implementation it is about.",
    )
    port_key = models.CharField(max_length=1000, help_text="The key of the argument.")
    compiled_jsonpath = models.TextField(
        help_text="The formula compiled to a PostgreSQL JSONPath predicate over the object and $agent."
    )
    call = models.JSONField(
        help_text="The pure blok call the frontend and the agent evaluate."
    )
    source = models.TextField(
        null=True, blank=True, help_text="The formula as its author wrote it."
    )

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["implementation", "port_key"],
                name="implementation_fit_unique_port",
            ),
        ]

    def __str__(self) -> str:
        return f"{self.implementation_id}: {self.port_key}"


class ImplementationInteraction(models.Model):
    """A blok an implementation asks a person through or shows them, declared with it (an
    `@ask` or `@inform` method of an interactions protocol): a task names it by `key`.

    The blok is a provided template of the agent's app held by implementations only
    (`held_by_action`), content-addressed and shared by every implementation declaring the same.
    takt writes these at registration and deletes a template once nothing holds or shows it.
    """

    implementation = models.ForeignKey(
        Implementation,
        on_delete=models.CASCADE,
        related_name="interactions",
        help_text="The implementation that declares it.",
    )
    key = models.CharField(
        max_length=1000,
        help_text="What a task names it by: `<parameter>.<method>` of the action's interactions protocol.",
    )
    role = models.CharField(
        max_length=16,
        choices=InteractionRole.choices,
        default=InteractionRole.ASK,
        db_default=InteractionRole.ASK,
        help_text="Whether a task holds on it until it is answered (ASK) or shows it and goes on (INFORM).",
    )
    description = models.TextField(
        null=True, blank=True, help_text="What it asks or shows, in a sentence."
    )
    blok = models.ForeignKey(
        "Blok",
        on_delete=models.PROTECT,
        related_name="interacted_by",
        help_text="The blok it is shown as.",
    )
    created_at = models.DateTimeField(auto_now_add=True, db_default=Now())
    updated_at = models.DateTimeField(auto_now=True, db_default=Now())

    class Meta:
        constraints = [
            models.UniqueConstraint(
                fields=["implementation", "key"],
                name="implementation_interaction_unique_key",
            ),
        ]

    def __str__(self) -> str:
        return f"{self.key} of {self.implementation}"
