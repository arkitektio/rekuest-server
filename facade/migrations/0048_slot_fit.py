from django.db import migrations, models


class Migration(migrations.Migration):

    dependencies = [
        ('facade', '0047_slot_params'),
    ]

    operations = [
        migrations.RemoveField(
            model_name='slot',
            name='accepts',
        ),
        migrations.AddField(
            model_name='slot',
            name='seat_tolerance',
            field=models.FloatField(blank=True, help_text="Set: a thing seats in it, its width and depth matching the box's within this many meters, no taller. Null: whatever fits in the box", null=True),
        ),
        migrations.AlterField(
            model_name='slot',
            name='affine_matrix',
            field=models.JSONField(help_text="Where a thing's base centre goes, fixed in its owner's frame (a contract: never moved by its owner): a 4x4 affine matrix, row-major, in meters with Y up"),
        ),
        migrations.AlterField(
            model_name='slot',
            name='extent',
            field=models.JSONField(blank=True, help_text='[x, y, z] in meters: its box, centred on its origin and rising from it. Null: a point', null=True),
        ),
        migrations.AlterField(
            model_name='thing',
            name='footprint',
            field=models.JSONField(blank=True, help_text='[x, y, z] in meters: the box it takes, its origin the base centre. Null: fit unchecked', null=True),
        ),
    ]
