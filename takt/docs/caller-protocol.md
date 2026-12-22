# Sub-assignment: assigning & controlling dependent work over the socket

> Code references are to takt's `facade` crate, `takt/crates/facade/src/`, unless a path
> says otherwise.

An agent running a task often needs to hand part of the job to another implementation. It does that
over the **same WebSocket it registered on**: assign a child task, drive its lifecycle
(cancel / interrupt / pause / resume), and observe the resulting events streamed back as `…Event`
mirrors. This document is that side of the wire: **what you send, what you get back.**

> **Roots are not assignable here.** Every socket assign must carry a `parent`. A root task must
> trace to an accountable human, so roots originate solely from a human-authenticated caller
> session: a person's app window on `/session` ([session-protocol.md](session-protocol.md)), or
> the GraphQL `assign` mutation, a one-shot session — see the human-root invariant in
> [provenance.md](provenance.md). Everyone on `/agi` is an agent.

It is the companion to [agent-protocol.md](agent-protocol.md) (the execution side — same socket,
same framing). Read that first for connect/register/heartbeat mechanics; this doc only covers
sub-assignment.

Key files: `messages.rs` (the frames; the wire types are the `rekuest-protocol` crate's),
`message_router.rs` (`route`, the dispatcher the socket and the HTTP intake share),
`persist/caller_ops.rs` (what an agent does as a caller), `caller_events.rs` (the mirror
mapping), `http_intake.rs` (the server-to-server HTTP path).

## 1. Connect & register

The first frame must be a `Register` (anything else closes the socket):

```jsonc
{ "type": "REGISTER", "token": "<jwt>", "session_id": "<per-process id>" }
```

| Field | Meaning |
| --- | --- |
| `token` | required — authenticates and resolves the `(client, user, organization)` identity |
| `force` | take over the agent's existing live connection (the singleton rule) |
| `session_id` | the per-process reclaim signal for in-flight work |

The server replies with `Init{ agent, hash, diagnostics, nonce, positions }` (see
[agent-protocol.md](agent-protocol.md)). After `Init` you may start sending assign and lifecycle
requests. They are numbered like reports (`pos`), so one the server took is never lost and one
sent again is skipped.

## 2. Assign dependent work — `AssignRequest`

`AssignRequest` is the socket sibling of the GraphQL `assign` mutation, restricted to *child*
tasks (fields mirror the server's `AssignInputModel`):

```jsonc
{
  "type": "ASSIGN_REQUEST",
  "reference": "my-stable-key-1",      // idempotency key (see below)
  "parent": "1200",                     // REQUIRED — the task you are running
  "implementation": "42",               // one targeting option (see table)
  "args": { "x": 1 }
}
```

| Field | Meaning |
| --- | --- |
| `reference` | **Idempotency key**, stable for a logical request. A resend (e.g. after reconnect) returns the *same* task with `created=false` rather than creating a duplicate. |
| `args` | The input ports → values map. |
| `action` / `action_hash` / `implementation` / `agent`+`interface` | **Targeting** — pick one: assign by action (the backend routes to a providing agent), by action hash, by a direct implementation id, or directly to an agent+interface. |
| `parent` | The parent task id — **required**. Omitting it is a parentless (root) assign and is refused: roots come only from a person's caller session (`/session`, or the GraphQL `assign` mutation). |
| `dependency` / `method` / `resolution` | Resolve a dependency when running inside a resolved task. |
| `step` / `capture` / `hooks` | Stop at first breakpoint / debug-capture mode / lifecycle hooks. |

**A stateful action names its agent.** An action whose definition is `stateful` reads or changes
the state of the agent that runs it, so it is never run on whichever agent offers it: `action` or
`action_hash` alone is refused (`A stateful action is assigned to a named agent: …`), also when
exactly one agent implements it. Name the agent: `implementation`, `agent` + `interface`, or
`action` (or `action_hash`) **together with `agent`**, which is "this action, on that agent". The
same holds for the GraphQL `assign` mutation, and for a schedule or a trigger, which is pinned
when it is written.

Through a dependency the agent was named when the parent was assigned. A dependency that binds a
stateful action is bound to **one** agent: a binding that more than one agent answers is refused
at the parent's assign (and reported by the dry run) with `A stateful action is bound to one
agent: …`. A demand that names its action by `hash` binds that action whatever the slot is called,
and a dependency that names no app is resolved to the agents that implement every hash it names.

**Reply — `AssignResponse`:**

```jsonc
{ "type": "ASSIGN_RESPONSE", "request": "<AssignRequest.id>",
  "reference": "my-stable-key-1", "task": "1234", "created": true, "error": null }
```

- `request` echoes the originating `AssignRequest.id`; `reference` echoes your idempotency key — use
  either to correlate the reply with your request **before** any task events arrive (those are
  keyed only by `task` id).
- `task` is the durable id you will key all subsequent mirrors on.
- `created=false` means a duplicate returned the existing task: the same `reference`, or the same
  `(parent, call_key)` / `(parent, parent_step)` for a child call. The child's events so far follow
  the response, as mirrors (live ones may overlap; drop duplicates by `event`), so a call re-issued
  by a resumed workflow gets a finished child's result.
- The response is a command (it carries `pos` and is kept until your `COMMAND_ACK` covers it), and
  it is numbered ahead of the events of the child it names.
- A bad request **NACKs** (`task=null`, `error` set — e.g. a missing `parent`) — it
  **never tears down the socket**, which would kill the agent's other work.

## 3. Drive the lifecycle (two-phase)

An agent controls tasks **it assigned** (ownership is the gate — controlling another caller's
work is rejected). Every control op is **two-phase**:

1. You send the request → the backend records a `-ING` event (you see a `…ingEvent` mirror) and
   broadcasts a control message to the *executing* agent. You get a `ControlResponse` ack.
2. The executing agent confirms with an event → the backend records the resolved `-ED` event (you
   see the `…edEvent` mirror).

The op **resolves only on the agent's confirmation** — a request alone is not terminal.

| You send | Forwarded to the agent as | Confirmed by | Resolves to | Terminal? |
| --- | --- | --- | --- | --- |
| `CancelRequest{ task, auto_interrupt? }` | `Cancel` (mother only) | `CancelledEvent` | `CANCELLED` | yes |
| `InterruptRequest{ task }` | `Interrupt` (**all children**) | `InterruptedEvent` | `INTERRUPTED` | yes |
| `PauseRequest{ task }` | `Pause` | `PausedEvent` | `PAUSED` | no (suspended) |
| `ResumeRequest{ task, step? }` | `Resume` | `ResumedEvent` | `RESUMED` | no (running) |

**Ack.** Over the socket a control request is not answered: it is numbered and kept until the
server has it, and what became of the task arrives as its `…Event` mirrors. A request that is
refused (not owned by you, unknown, already terminal) is logged and changes nothing, **without**
closing the socket. Over the HTTP intake, where there is no stream to wait on, the response is a
`ControlResponse`:

```jsonc
{ "type": "CONTROL_RESPONSE", "request": "<request.id>",
  "task": "1234", "accepted": true, "error": null }
```

**Cancel vs interrupt.** `cancel` is the *nice* path — sent only to the mother, which winds its own
children down. `interrupt` is *forceful* — propagated to every still-running descendant. Both are
two-phase: a silent agent is not force-killed by either.

**`auto_interrupt`** (on `CancelRequest`, seconds, default `None`): if the cancel is not confirmed
within the window, the backend auto-escalates to an interrupt on the same task. `None`
disables escalation — the cancel then stays pending (`CANCELLING`) until the agent confirms or you
escalate manually by sending a `InterruptRequest`.

**`step`** (on `ResumeRequest`): `step=true` resumes only to the next breakpoint; `step=false`
runs on freely.

## 4. Observe results — the `…Event` mirror stream

Every `TaskEvent` for a task you assigned is streamed back as an `…Event` message
(`build_execution_event` in `caller_events.rs` maps each `TaskEventKind` to its mirror):

| Phase | Mirrors |
| --- | --- |
| dispatch / progress | `BoundEvent`, `QueuedEvent`, `StartedEvent`, `ProgressEvent`, `DelegateEvent`, `LogEvent`, `YieldEvent` |
| cancel / interrupt | `CancellingEvent` → `CancelledEvent`, `InterruptingEvent` → `InterruptedEvent` |
| pause / resume | `PausingEvent` → `PausedEvent`, `ResumingEvent` → `ResumedEvent` |
| held | `HeldEvent` (`prompt`): the child waits for a person; approved, it goes on with `QueuedEvent`; denied, it ends with `DeniedEvent` (`answer`), never having run |
| terminal | `CompletedEvent`, `FailedEvent`, `CriticalEvent`, `LostEvent` (`started`, `last_progress`, `effects`, `reason`: see [workflows.md](workflows.md)) |

Every mirror carries (`ExecutionEvent` base):

- `task` — the correlation key you learned from `AssignResponse`.
- `event` — the originating `TaskEvent` id (a stable dedup handle).

**A socket agent's mirrors are commands.** The mirror of a child's event is written with the event
itself, carries `pos`, and is kept until your `COMMAND_ACK` covers it: what a child did while you
were away is there when you are back, in order. Two things are not kept for an agent that is away,
because they are only worth something to one that listens: `LOG`, and `PROGRESS`, whose fan-out is
also thinned to the newest per interval. A new process is not sent its predecessor's mirrors; a
workflow that finds its child again gets the child's events behind the `AssignResponse`.

A caller that waits and hears nothing may ask (`INQUIRE_REQUEST`, see
[agent-protocol.md](agent-protocol.md)); if the task has ended, its events are sent again.

Mirrors for anyone else (a probe's events, a caller that is not a socket agent running the parent)
are fanned out over the `task_caller_{caller_id}` channel-layer group (see
[realtime.md](../../docs/design/realtime.md)), best effort; the persisted `TaskEvent` log is the
durable source there.

```mermaid
sequenceDiagram
    autonumber
    participant C as Caller
    participant R as Rekuest (router + backend)
    participant E as Executor agent
    C->>R: AssignRequest{reference, implementation, args}
    R-->>C: AssignResponse{task}
    R->>E: Assign
    E->>R: ProgressEvent
    R-->>C: ProgressEvent
    E->>R: DoneEvent
    R-->>C: CompletedEvent
```

```mermaid
sequenceDiagram
    autonumber
    participant C as Caller
    participant R as Rekuest
    participant E as Executor agent
    C->>R: CancelRequest{task, auto_interrupt?}
    R-->>C: ControlResponse{accepted}
    R-->>C: CancellingEvent
    R->>E: Cancel
    alt agent confirms in time
        E->>R: CancelledEvent
        R-->>C: CancelledEvent (terminal)
    else auto_interrupt window elapses
        R->>E: Interrupt (escalation)
        R-->>C: InterruptingEvent
        E->>R: InterruptedEvent
        R-->>C: InterruptedEvent (terminal)
    end
```

## 5. Server-to-server callers (HTTP intake)

An agent without a persistent socket (a HookAgent / another service) can use the HTTP intake at
**`POST /agi/http/{agent_id}`** (`http_intake.rs`; the route is in
`takt/crates/rekuest-server/src/urls.rs`). The body is the same FromAgent message JSON; it must
be HMAC-signed with the agent's `hook_url_secret` (one of this hub's own services signs with its
instance key instead, `service_trust.rs`). The request is verified, parsed, and routed through
the **same** `message_router::route` the socket uses — so `AssignRequest` / `CancelRequest` / …
behave identically, and so do
`Shelve` / `Unshelve`. The socket `Register` (which also carries the declaration) has no HTTP
counterpart — the intake needs an existing webhook agent to verify the signature against — so
`ensureAgent{kind, hook_url, hook_url_secret}` and `implementAgent` remain a HookAgent's bootstrap.
The reply
(`AssignResponse` / `ControlResponse` / …) is returned in the **HTTP response** instead of over a
socket. Such a caller that is itself a webhook agent receives its `…Event` mirrors as signed POSTs
to its `hook_url`.

### Signing a request

Unlike a socket, an HTTP request has no session: it must stand on its own, or a captured one can be
replayed forever against any replica. So the signature covers a **timestamp and the agent id**, not
just the body (`hooks.rs`):

```
X-Rekuest-Signature-V1: t=<unix seconds>,v1=<hex>
    hex = HMAC-SHA256(hook_url_secret, f"v1:{agent_id}:{t}:" + body)
```

* the timestamp bounds how long a captured request stays usable (`rekuest.hook_max_skew`,
  default 300 s, checked in both directions) and is inside the signed payload, so it cannot be edited;
* the agent id is bound in because two HookAgents may share a secret;
* the digest is claimed once in redis, shared by every replica. A replayed **report** gets `200 {}`
  without being persisted twice, a replayed **`AssignRequest`** is routed anyway (it is
  idempotent on `(caller, reference)`, so it returns the same task with `created=False`), and a
  replayed **control request** gets `409` — an instruction the server did not apply must not be
  acked. Fire-and-forget events (`Yield`/`Log`/`Progress`) are simply accepted and dropped, which
  is what makes an ordinary HTTP retry safe.

The legacy `X-Rekuest-Signature` header (HMAC over the body alone, with no replay protection) is
still accepted while `rekuest.hook_signature_mode` is `compat`, and both headers are sent outbound.
Set it to `strict` once your HookAgents sign V1.

## Quick reference — what the caller sends

| Send (FromAgent) | Get back (ToAgent) | Then observe (mirrors) |
| --- | --- | --- |
| `Register{token, session_id, name, hash, implementations, states, locks, bloks}` | `Init{agent, hash, diagnostics, nonce, positions}` (or `ProtocolError` + close) | — |
| `Shelve{ref, identifier, resource_id, label?, description?}` | nothing | `Collect{drawers}` when the server wants them dropped |
| `Unshelve{ref, drawer}` | nothing | — |
| `CollectRequest{parent, drawers}` | nothing | the agent that keeps them gets `Collect{drawers}` |
| `AssignRequest{reference, parent, …targeting…, args}` | `AssignResponse{task, created, error}` | `BoundEvent/Queued/Assigned/Progress/Yield/Log/…` then `CompletedEvent/Error/Critical` |
| `CancelRequest{task, auto_interrupt?}` | nothing (HTTP: `ControlResponse`) | `CancellingEvent` → `CancelledEvent` (or escalated → `InterruptedEvent`) |
| `InterruptRequest{task}` | nothing (HTTP: `ControlResponse`) | `InterruptingEvent` → `InterruptedEvent` |
| `PauseRequest{task}` | nothing (HTTP: `ControlResponse`) | `PausingEvent` → `PausedEvent` |
| `ResumeRequest{task, step?}` | nothing (HTTP: `ControlResponse`) | `ResumingEvent` → `ResumedEvent` |

### Signals from hub services

A hub service announces that something happened to one of its objects with
**`POST /agi/signal/{service}`** (`signal_intake.rs`). The service is one of
`rekuest.services`; the request carries a service token signed with that service's
instance key, bound to the path and the body. The signal is stored and answered `202` at once;
a resend with the same `id` is a no-op. Matching it to triggers and firing them is the
`triggers` sweep (see [task-lifecycle.md](task-lifecycle.md)).

## See also

- [agent-protocol.md](agent-protocol.md) — registration, liveness and execution on the same socket.
- [task-lifecycle.md](task-lifecycle.md) — the Task event state machine.
- [realtime.md](../../docs/design/realtime.md) — the `task_caller_{id}` fan-out the mirrors ride on.
- [identity.md](../../docs/design/identity.md) — the Caller identity and ownership.

## Probes over the socket

`PROBE_REQUEST` fires an ephemeral probe under the requesting agent's own identity
(the socket twin of the GraphQL `probe` mutation); the backend answers with
`PROBE_RESPONSE` (`probe` id or `error`). The probe's events then stream back as the
usual `…Event` mirrors whose `task` is the `p-…` probe id and whose `event` comes
from the per-probe counter. Probe frames (Assign/Cancel/Pause/Resume) ride a priority
lane: they jump the agent's commands, carry no position, and go in the order they were given.
