import django.db.models.deletion
from django.db import migrations, models


class Migration(migrations.Migration):
    """Rooms own no slots (a bench is a thing), and no workflow takes slot params."""

    dependencies = [
        ("facade", "0048_slot_fit"),
    ]

    operations = [
        migrations.RemoveConstraint(model_name="slot", name="slot_one_owner"),
        migrations.RemoveConstraint(model_name="slot", name="slot_unique_name_per_space"),
        migrations.RemoveConstraint(model_name="slot", name="slot_unique_name_per_agent"),
        # Room slots have nowhere to go.
        migrations.RunSQL(
            "DELETE FROM facade_slot WHERE agent_id IS NULL", migrations.RunSQL.noop
        ),
        migrations.RemoveField(model_name="slot", name="space"),
        migrations.AlterField(
            model_name="slot",
            name="agent",
            field=models.ForeignKey(
                help_text="The agent or thing it belongs to: it moves with it. A room has none",
                on_delete=django.db.models.deletion.CASCADE,
                related_name="slots",
                to="facade.agent",
            ),
        ),
        migrations.AddConstraint(
            model_name="slot",
            constraint=models.UniqueConstraint(
                fields=("agent", "name"), name="slot_unique_name_per_agent"
            ),
        ),
        migrations.RemoveField(model_name="implementation", name="slot_params"),
        migrations.RemoveField(model_name="task", name="slot_bindings"),
        migrations.AlterField(
            model_name="implementation",
            name="routes",
            field=models.JSONField(
                blank=True,
                help_text="The routes it moves things along (RFC-2): [{key, mover, source, target, multi}], over its dependency keys ('opentrons.sample', 'opentrons.rack[*]'). Bound when used; shown as a forecast",
                null=True,
            ),
        ),
    ]
