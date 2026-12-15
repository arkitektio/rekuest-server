from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0041_task_trigger_cascade"),
    ]

    operations = [
        migrations.AddField(
            model_name="task",
            name="remind_before_seconds",
            field=models.PositiveIntegerField(
                blank=True,
                help_text="A scheduled task reminds this long before `not_before` (an UPCOMING log event). NULL: the server's default (15 minutes); 0: never.",
                null=True,
            ),
        ),
        migrations.AddField(
            model_name="task",
            name="reminded_at",
            field=models.DateTimeField(
                blank=True,
                help_text="When it reminded; cleared by reschedule and reassign, so it reminds again.",
                null=True,
            ),
        ),
        migrations.AddIndex(
            model_name="task",
            index=models.Index(
                condition=models.Q(
                    ("dispatch_attempts", 0),
                    ("is_done", False),
                    ("not_before__isnull", False),
                    ("reminded_at__isnull", True),
                ),
                fields=["not_before"],
                name="task_remind_due_idx",
            ),
        ),
    ]
