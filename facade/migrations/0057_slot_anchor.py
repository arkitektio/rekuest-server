"""Slots that move with their owner, and slots reachable only in some of its states (RFC-2)."""

from django.db import migrations, models


class Migration(migrations.Migration):
    dependencies = [
        ("facade", "0056_body_cascade"),
    ]

    operations = [
        migrations.AlterField(
            model_name="slot",
            name="affine_matrix",
            field=models.JSONField(
                blank=True,
                help_text="Where a thing's base centre goes, fixed in its owner's frame (a contract: never moved by its owner): a 4x4 affine matrix, row-major, in meters with Y up. Null: it moves with its owner (`anchor`), so no route ends there",
                null=True,
            ),
        ),
        migrations.AddField(
            model_name="slot",
            name="anchor",
            field=models.CharField(
                blank=True,
                help_text="The point of its owner's scene blok (an `Anchor`) it is drawn at. Drawn only, never trusted",
                max_length=200,
                null=True,
            ),
        ),
        migrations.AddField(
            model_name="slot",
            name="reachable_when",
            field=models.JSONField(
                blank=True,
                help_text="What its owner's own state must hold for a route to end at its pose: [{state, path, operator, value}]. Null: always",
                null=True,
            ),
        ),
    ]
