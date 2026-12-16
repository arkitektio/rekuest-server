from enum import Enum

import strawberry
from django.db.models import TextChoices


class AgentEventChoices(TextChoices):
    DISCONNECT = "DISCONNECT", "Disconnect (Agent disconnected)"
    CONNECT = "CONNECT", "Connect (Agent connected)"


@strawberry.enum
class AgentKind(str, Enum):
    WEBSOCKET = "WEBSOCKET"
    WEBHOOK = "WEBHOOK"
    #: A person: no socket, no heartbeat; work waits in their inbox.
    HUMAN = "HUMAN"
    #: A physical thing that never acts (a holder, a bench): the server serves its builtins.
    THING = "THING"
