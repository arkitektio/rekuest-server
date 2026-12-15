from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0036_human_agents"),
    ]

    operations = [
        migrations.AddField(
            model_name="task",
            name="duration_seconds",
            field=models.PositiveIntegerField(
                blank=True,
                help_text="How long the task is expected to take, in seconds: what its bookings and the calendar assume. Set on assign or reschedule, else the implementation's estimate. NULL: not worked out (an immediate task without bookings).",
                null=True,
            ),
        ),
        migrations.AddField(
            model_name="task",
            name="duration_explicit",
            field=models.BooleanField(
                db_default=False,
                default=False,
                help_text="Whether `duration_seconds` was given by a person; otherwise it is the estimate, worked out again on reassign.",
            ),
        ),
    ]
