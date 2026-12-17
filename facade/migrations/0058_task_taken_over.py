"""Who took a dependency of a run over, beside what was planned (RFC-2)."""

from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0057_slot_anchor"),
    ]

    operations = [
        migrations.AddField(
            model_name="task",
            name="taken_over",
            field=models.JSONField(
                blank=True,
                help_text="Dependencies a person does by hand for the rest of the run: {key: {agent, user, at}}. `dependencies` keeps what was planned",
                null=True,
            ),
        ),
    ]
