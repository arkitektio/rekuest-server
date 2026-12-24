"""Probes are gone; the retention sweep of ephemeral tasks gets its index.

``allow_probe`` stays in the database (it has a default), for the previous release writes it; a
later migration drops it.
"""

from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0064_contract_hash"),
    ]

    operations = [
        migrations.SeparateDatabaseAndState(
            state_operations=[
                migrations.RemoveField(model_name="action", name="allow_probe"),
            ],
        ),
        migrations.AlterField(
            model_name="task",
            name="ephemeral",
            field=models.BooleanField(
                db_default=False,
                default=False,
                help_text="Dropped a while after it ends (the ephemeral retention) and never offered for replay: a call made with ``ephemeral``, a schedule's ``ephemeral_runs``, and what those call.",
            ),
        ),
        migrations.AddIndex(
            model_name="task",
            index=models.Index(
                condition=models.Q(
                    ("ephemeral", True),
                    ("is_done", True),
                ),
                fields=["finished_at"],
                name="task_ephemeral_idx",
            ),
        ),
    ]
