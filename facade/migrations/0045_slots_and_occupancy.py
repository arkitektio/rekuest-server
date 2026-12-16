import django.db.models.deletion
import django.db.models.functions.datetime
from django.conf import settings
from django.db import migrations, models


class Migration(migrations.Migration):

    dependencies = [
        ('facade', '0044_dependency_thing_design'),
        migrations.swappable_dependency(settings.AUTH_USER_MODEL),
    ]

    operations = [
        migrations.CreateModel(
            name='Occupancy',
            fields=[
                ('id', models.BigAutoField(auto_created=True, primary_key=True, serialize=False, verbose_name='ID')),
                ('label', models.CharField(help_text="What fills it: 'tips'", max_length=200)),
                ('note', models.TextField(blank=True, null=True)),
                ('filled_at', models.DateTimeField(auto_now_add=True, db_default=django.db.models.functions.datetime.Now())),
                ('emptied_at', models.DateTimeField(blank=True, null=True)),
            ],
        ),
        migrations.CreateModel(
            name='Slot',
            fields=[
                ('id', models.BigAutoField(auto_created=True, primary_key=True, serialize=False, verbose_name='ID')),
                ('name', models.CharField(max_length=200)),
                ('affine_matrix', models.JSONField(help_text='Its origin, relative to its owner: a 4x4 affine matrix, row-major, in meters with Y up')),
                ('extent', models.JSONField(blank=True, help_text='[x, y, z] in meters: the box from its origin something goes in. Null: a point', null=True)),
                ('accepts', models.CharField(blank=True, help_text="The label of what goes in ('holder'); null takes anything", max_length=200, null=True)),
                ('declared', models.BooleanField(db_default=False, default=False, help_text="Declared by its agent's app: replaced when it registers")),
                ('created_at', models.DateTimeField(auto_now_add=True, db_default=django.db.models.functions.datetime.Now())),
            ],
        ),
        migrations.RemoveConstraint(
            model_name='spot',
            name='spot_unique_name',
        ),
        migrations.RemoveField(
            model_name='placement',
            name='spot',
        ),
        migrations.AddField(
            model_name='implementation',
            name='place_requires',
            field=models.JSONField(blank=True, help_text="Where its dependencies must be before it runs (RFC-2): [{kind: AT|FILLED, thing?, owner, slot, label?}], owner a dependency key or 'room:<ref>'. Unmet holds it", null=True),
        ),
        migrations.AddField(
            model_name='thing',
            name='footprint',
            field=models.JSONField(blank=True, help_text='[x, y, z] in meters: the box it takes. Null: fit unchecked', null=True),
        ),
        migrations.AddField(
            model_name='occupancy',
            name='creator',
            field=models.ForeignKey(blank=True, null=True, on_delete=django.db.models.deletion.SET_NULL, to=settings.AUTH_USER_MODEL),
        ),
        migrations.AddField(
            model_name='occupancy',
            name='task',
            field=models.ForeignKey(blank=True, help_text='The task that filled it, if one did', null=True, on_delete=django.db.models.deletion.SET_NULL, related_name='+', to='facade.task'),
        ),
        migrations.AddField(
            model_name='slot',
            name='agent',
            field=models.ForeignKey(blank=True, help_text='The agent or thing it belongs to: it moves with it', null=True, on_delete=django.db.models.deletion.CASCADE, related_name='slots', to='facade.agent'),
        ),
        migrations.AddField(
            model_name='slot',
            name='creator',
            field=models.ForeignKey(blank=True, null=True, on_delete=django.db.models.deletion.SET_NULL, to=settings.AUTH_USER_MODEL),
        ),
        migrations.AddField(
            model_name='slot',
            name='space',
            field=models.ForeignKey(blank=True, help_text='The room it belongs to (a bench position)', null=True, on_delete=django.db.models.deletion.CASCADE, related_name='slots', to='facade.space'),
        ),
        migrations.AddField(
            model_name='occupancy',
            name='slot',
            field=models.ForeignKey(on_delete=django.db.models.deletion.CASCADE, related_name='fills', to='facade.slot'),
        ),
        migrations.AddField(
            model_name='placement',
            name='slot',
            field=models.ForeignKey(blank=True, help_text="The slot it was put in: its pose is relative to the slot's origin", null=True, on_delete=django.db.models.deletion.SET_NULL, related_name='placements', to='facade.slot'),
        ),
        migrations.RemoveField(
            model_name='spot',
            name='creator',
        ),
        migrations.RemoveField(
            model_name='spot',
            name='space',
        ),
        migrations.AddConstraint(
            model_name='slot',
            constraint=models.CheckConstraint(condition=models.Q(models.Q(('agent__isnull', False), ('space__isnull', True)), models.Q(('agent__isnull', True), ('space__isnull', False)), _connector='OR'), name='slot_one_owner'),
        ),
        migrations.AddConstraint(
            model_name='slot',
            constraint=models.UniqueConstraint(condition=models.Q(('agent__isnull', False)), fields=('agent', 'name'), name='slot_unique_name_per_agent'),
        ),
        migrations.AddConstraint(
            model_name='slot',
            constraint=models.UniqueConstraint(condition=models.Q(('space__isnull', False)), fields=('space', 'name'), name='slot_unique_name_per_space'),
        ),
        migrations.AddIndex(
            model_name='occupancy',
            index=models.Index(condition=models.Q(('emptied_at__isnull', True)), fields=['slot'], name='occupancy_open_idx'),
        ),
        migrations.DeleteModel(
            name='Spot',
        ),
    ]
