"""A thing's look as a blok (RFC-2): its uploaded model, drawn by a default scene blok.

Every thing with a model is drawn the way an app's agent is: by its default scene blok, fitted
into its extent. One blok of the organization (``Thing model``) shows ``agents.thing.assets.model``,
the model a thing declares as its asset; each thing with a model has it materialized for
itself (declared by the thing, so it changes only with the thing's model).
"""

from __future__ import annotations

from django.db import transaction

from facade import models
from facade.blok_revisions import BlokContent, commit_revision
from facade.mutations.blok import STANDARD_MODULE_NAME, _parsed
from facade.mutations.materialized_blok import write_mappings
from rekuest_core import enums as renums
from rekuest_core.inputs import models as rimodels

THING_BLOK = "Thing model"
"""The name of the organization's blok a thing's model is drawn with."""

THING_VIEW = "model"
"""The name of a thing's materialization of it: its default scene blok."""

MODULE = STANDARD_MODULE_NAME

DEPENDENCY = "thing"
"""The key the blok reads the thing under: ``agents.thing.assets.model``."""

SOURCE = """<Blok kind="custom" context="scene">
  <Scene>
    <Model src={agents.thing.assets.model} />
  </Scene>
</Blok>"""


def _blok(agent: models.Agent) -> models.Blok:
    """The ``Thing model`` blok of ``agent``'s organization, made (or brought up to date) on
    first use; made by the thing's owner."""
    module, _ = models.Module.objects.get_or_create(
        name=MODULE, organization_id=agent.organization_id
    )
    blok, _ = models.Blok.objects.get_or_create(
        organization_id=agent.organization_id,
        name=THING_BLOK,
        app=None,
        defaults=dict(
            description="A thing's uploaded model: drawn in rooms, fitted into its extent.",
            module=module,
            creator=agent.user,
        ),
    )
    components = [
        component.model_dump(mode="json", exclude_none=True)
        for component in _parsed(SOURCE)
    ]
    content = BlokContent(
        components=components,
        context=renums.ComponentContext.SCENE,
        module=module,
        dependencies=[
            rimodels.AgentDependencyInputModel(
                key=DEPENDENCY, description="The thing it draws"
            )
        ],
    )
    content.check()
    # Content equal to the head's commits nothing.
    commit_revision(
        blok,
        content,
        base=None,
        guarded=False,
        author=None,
        message="The look of a thing's model",
    )
    blok.refresh_from_db()
    return blok


@transaction.atomic
def draw_thing(agent: models.Agent) -> None:
    """Give ``agent`` (a thing) its default scene blok when it has a model, and take it away
    when it has none."""
    has_model = models.AgentAsset.objects.filter(agent=agent, name="model").exists()
    existing = models.MaterializedBlok.objects.filter(
        declared_by=agent, name=THING_VIEW
    ).first()
    if not has_model:
        if existing is not None:
            existing.delete()
        return
    blok = _blok(agent)
    mblok = existing or models.MaterializedBlok(declared_by=agent, name=THING_VIEW)
    mblok.blok = blok
    mblok.is_default = True
    mblok.description = f"How {agent.name} looks"
    mblok.save()
    write_mappings(mblok, {DEPENDENCY: agent})
