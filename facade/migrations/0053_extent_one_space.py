"""An agent's extent (RFC-2): one box for every agent, a thing's included; in one room at a time.

``Agent.footprint`` is renamed ``extent``, and a thing's own ``footprint`` moves onto its agent
(where the agent had none). An agent placed in several rooms keeps the room it was placed in
last: a frame stands in one room.
"""

from django.apps.registry import Apps
from django.db import migrations, models
from django.db.backends.base.schema import BaseDatabaseSchemaEditor
from django.db.models import Max


def thing_boxes_onto_agents(
    apps: Apps, schema_editor: BaseDatabaseSchemaEditor
) -> None:
    Thing = apps.get_model("facade", "Thing")
    Agent = apps.get_model("facade", "Agent")
    for thing in Thing.objects.exclude(footprint__isnull=True).only(
        "agent_id", "footprint"
    ):
        Agent.objects.filter(pk=thing.agent_id, extent__isnull=True).update(
            extent=thing.footprint
        )


def agent_boxes_onto_things(
    apps: Apps, schema_editor: BaseDatabaseSchemaEditor
) -> None:
    Thing = apps.get_model("facade", "Thing")
    for thing in Thing.objects.select_related("agent").exclude(
        agent__extent__isnull=True
    ):
        thing.footprint = thing.agent.extent
        thing.save(update_fields=["footprint"])


def one_room_each(apps: Apps, schema_editor: BaseDatabaseSchemaEditor) -> None:
    Placement = apps.get_model("facade", "Placement")
    doubled = (
        Placement.objects.values("agent_id")
        .annotate(count=models.Count("id"), last=Max("updated_at"))
        .filter(count__gt=1)
    )
    for row in doubled:
        kept = (
            Placement.objects.filter(agent_id=row["agent_id"])
            .order_by("-updated_at", "-id")
            .first()
        )
        Placement.objects.filter(agent_id=row["agent_id"]).exclude(pk=kept.pk).delete()


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0052_route_teaching"),
    ]

    operations = [
        migrations.RenameField(
            model_name="agent", old_name="footprint", new_name="extent"
        ),
        migrations.AlterField(
            model_name="agent",
            name="extent",
            field=models.JSONField(
                blank=True,
                help_text="[x, y, z] in meters: the box it takes in a room, its origin the base centre (Y up, +Z front), as its app declared it or (a thing) as it was given. What makes it placeable; its default scene blok is drawn fitted into it.",
                null=True,
            ),
        ),
        migrations.RunPython(thing_boxes_onto_agents, agent_boxes_onto_things),
        migrations.RemoveField(model_name="thing", name="footprint"),
        migrations.RunPython(one_room_each, migrations.RunPython.noop),
        migrations.AddConstraint(
            model_name="placement",
            constraint=models.UniqueConstraint(
                fields=("agent",), name="placement_one_per_agent"
            ),
        ),
    ]
