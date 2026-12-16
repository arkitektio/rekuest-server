import django.db.models.deletion
import django.db.models.functions.datetime
from django.conf import settings
from django.db import migrations, models


class Migration(migrations.Migration):

    dependencies = [
        ('facade', '0045_slots_and_occupancy'),
        migrations.swappable_dependency(settings.AUTH_USER_MODEL),
    ]

    operations = [
        migrations.AddField(
            model_name='dependency',
            name='slots',
            field=models.JSONField(blank=True, help_text="Slots the bound agent must have (RFC-2): [{name, extent?, family}]; a family is named 'rack' and matches 'rack[0]', 'rack[1]', …", null=True),
        ),
        migrations.AddField(
            model_name='implementation',
            name='routes',
            field=models.JSONField(blank=True, help_text="The routes it moves things along (RFC-2): [{key, mover, source, target, multi}], over its dependency keys ('opentrons.sample', 'opentrons.rack[*]'). Bound when used; shown as a forecast", null=True),
        ),
        migrations.AddField(
            model_name='placement',
            name='moving_to',
            field=models.ForeignKey(blank=True, help_text='While MOVING: the slot it is being carried to', null=True, on_delete=django.db.models.deletion.SET_NULL, related_name='+', to='facade.slot'),
        ),
        migrations.AddField(
            model_name='placement',
            name='state',
            field=models.CharField(choices=[('PLACED', 'Placed'), ('MOVING', 'Moving'), ('UNSURE', 'Unsure')], db_default='PLACED', default='PLACED', help_text='PLACED: last known here; MOVING: being carried to `moving_to`; UNSURE: a move into or out of here failed', max_length=10),
        ),
        migrations.AddField(
            model_name='placement',
            name='state_task',
            field=models.ForeignKey(blank=True, help_text='The task that moved it last, or is moving it', null=True, on_delete=django.db.models.deletion.SET_NULL, related_name='+', to='facade.task'),
        ),
        migrations.CreateModel(
            name='TaughtRoute',
            fields=[
                ('id', models.BigAutoField(auto_created=True, primary_key=True, serialize=False, verbose_name='ID')),
                ('handle', models.CharField(help_text="The app's own name for it (a trajectory): handed back when the route is used", max_length=1000)),
                ('conditions', models.JSONField(blank=True, help_text='What must hold to use it: {empty: [slot ids]}', null=True)),
                ('taught_at', models.DateTimeField(auto_now=True, db_default=django.db.models.functions.datetime.Now())),
                ('from_slot', models.ForeignKey(on_delete=django.db.models.deletion.CASCADE, related_name='+', to='facade.slot')),
                ('mover', models.ForeignKey(on_delete=django.db.models.deletion.CASCADE, related_name='taught_routes', to='facade.agent')),
                ('taught_by', models.ForeignKey(blank=True, null=True, on_delete=django.db.models.deletion.SET_NULL, to=settings.AUTH_USER_MODEL)),
                ('to_slot', models.ForeignKey(on_delete=django.db.models.deletion.CASCADE, related_name='+', to='facade.slot')),
            ],
            options={
                'constraints': [models.UniqueConstraint(fields=('mover', 'from_slot', 'to_slot'), name='taught_route_unique')],
            },
        ),
    ]
