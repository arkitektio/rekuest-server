"""What an agent could reach in theory (RFC-2), as its app declares it."""

from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0053_extent_one_space"),
    ]

    operations = [
        migrations.AddField(
            model_name="agent",
            name="reach",
            field=models.JSONField(
                blank=True,
                help_text="What it could reach in theory, at its grip point and in its frame (meters, Y up): {outer, inner} a shell around its centre, or {extent} a box; posed by affine_matrix. Outside is impossible, inside only maybe. Null: unknown, unchecked.",
                null=True,
            ),
        ),
    ]
