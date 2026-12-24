# RFC-2: Things and resources

**Status:** Accepted (2026-12-15), rewritten after discussion; phases 1–2 built in their first form
(Part 2 changes them). Builds on RFC-1: whether rekuest learns opening hours, and how a task names
what it occupies.

Tasks occupy physical things: a vibratome, a bench, a sample holder, a robot, a person's time.
Today a booking names one as `(identifier, object)` and knows nothing else; when a thing is open,
where it is, and who moved it are nowhere in rekuest, and mikro, which knows some of it, may not be
called.

## Principles

- **Everything physical is an agent.** Some run their own code (a robot, a microscope's software),
  some are people (`HUMAN`), some are things that never act (`THING`). The server serves the last
  two.
- **rekuest never interprets what a thing is.** No kinds to match, no needs, no ontology. A thing
  is bound by name, by a person or a workflow; a kind label only filters pickers.
- **Every change is a task.** Moving a holder is a task on it, so who moved it, when and why is its
  task list.
- **Bookings are scheduling, not enforcement** (RFC-1). Who has it now is a lock, and an agent
  always grants its own (Part 6c); for a thing the server is the agent.
- **mikro → rekuest only** (the direction rule): mikro stores rekuest ids and may call rekuest;
  rekuest holds opaque `(identifier, object)` references, shown through the owning service
  client-side, never read or called.
- **Samples are not things.** A brain, its slices, a plate's contents are mikro entities, tracked by
  provenance. They sit in things (a holder), recorded as a reference.

| | acts | booked | placed | example |
|---|---|---|---|---|
| app agent | its code | if it has a profile | its placement | arkirino, confocal software |
| `HUMAN` | the person | if they have a profile | — | Alice |
| `THING` | never; server-served builtins | if it has a profile | its placement | vibratome, bench, holder 3 |

## Part 1: Things

- **`AgentKind.THING`**, each under a server client of its own (`rekuest:thing:<uuid>`, app
  `rekuest.thing`), made by a `rekuest_coordinator` (`createThing(name, label?, design?)`); its user
  is its creator. Agents stay unique per (client, user, organization).
- **Always available, never picked.** Nothing is delivered and no heartbeat is expected; a resolver
  never picks a thing on its own (as for people): it is bound by name.
- **Builtins, completed by takt at once:**
  - `place(at)`: it is now there (Part 3). A report, not a command: whoever moved it reports it.
  - `set(patch)`: its state (later, Part 7).
- **One lock, `moving`**, which `place` requires, as a stage's `move` requires its motion lock:
  one task at a time moves a thing, and says where it is (Part 6c).
- **Kept out of agent lists and pickers** by default; they have their own list. `label` (free
  text: "holder", "vibratome") filters that list and pickers, nothing else.

## Part 2: Booking profiles

What makes an agent bookable. One per agent, optional (a service that runs many tasks at once has
none). Today's `Resource` model, with `agent` required.

```
Resource            (the booking profile of an agent)
  agent         → Agent            required, one each
  capacity      1                  how many tasks may hold it at once (an incubator: 6)
  timezone, weekly                 hours it is bookable; null: any time (mikro's SetupHours shape)
  link          (identifier, object)  optional, opaque: "@mikro/setup", "12"; unique per org

ResourceBlock
  resource, start, end, reason     closed (repairs, holidays)
  source                           null: made here; else the busy feed it came from (Part 6)
```

- **Booking** keeps `(identifier, object)` and gains `resource`. Assign's `resources` takes
  resource ids, or a pair resolved through `link`; a pair nothing links books as before. Linking
  adopts the pair's earlier bookings.
- **Free** for `[start, end)`: inside its hours, no block, fewer than `capacity` bookings. Planned
  work may book anyway, flagged (`clashes`, `overbooked`, `outsideHours`, `blockedBy`); work that
  runs now is refused (`NOW_ONLY`) or moved (`ALLOW_SCHEDULE`).
- **An agent is occupied by its own tasks**, computed from their spans, never stored: a
  microscope's thousand snaps write no thousand bookings.
- Query: `resources`, `resource.bookings(start, end)`, and availability for named resources
  ("which of these are free 14–16", "when are these first free together for 2 h").

## Part 3: Place, slots and routes

A Space is a room; `Placement(space, agent, pose)` places agents and things in it. Code never
names a room: a workflow needs an arrangement in which its movers reach the slots it uses,
wherever that is.

- **Geometry.** Y up (glTF, three.js), meters on the wire. A placed thing's origin is its base
  centre. Code writes lengths with units (`"127.76 mm"`, pint or kanne quantities), never bare
  numbers. An agent is placeable by its footprint (`app.footprint(...)`) or default scene blok,
  authored base-centred; a thing by its model or footprint. Slots need it.
- **Slots.** A place for one occupant, owned by an agent or a thing, never a room: a name, where it is,
  and a fit: `Within(extent)` takes what fits in its box (centred on
  its origin, rising from it), `Seat(extent, tolerance)` what seats in it (width and depth
  within the tolerance, no taller). Agents that run code declare theirs with their app
  (`app.slot("in", pose=Pose(...), fit=...)`), things theirs from their design at `createThing`:
  a bench is a thing. Standards (SBS) are fits in plugins
  (`arkitekt-labware`), never in the spec.
- **Where a slot is: a pose, an anchor, or both.**
  - `pose` is a contract: fixed in its owner's frame, never moved by its owner. Only a slot with
    a pose is reachable: a route's end, taught, stale when its frame is re-placed.
  - `anchor` names a point in the owner's default scene blok (`<Anchor name="stage" node="..."/>`,
    base catalog minor 9), placed by the blok from the
    owner's state (a gripper, a stage insert, a mobile robot's tray). Drawn there, never trusted:
    the server never knows where it is. An anchor-only slot holds things (occupancy, misfit) but
    is never a route's end.
  - Both: reachable at its pose only while `reachable_when` holds, a list of requirements on the
    owner's own state (`stage.position == "load"`). Without one it is anchor-only.
    A move checks them with the route, on what the owner last reported; unmet holds the move
    ("microscope.stage is out of reach: Stage/position must be "load" (now "imaging")."). The
    forecast leaves them out: the workflow brings the owner there first. Holding them through the
    move is a lock on the owner (Part 6c). It holds a person's
    move as it does a robot's. A pose with `reachable_when` and no anchor is fine: a door.
  - Occupancy is not position: a thing stays in its slot wherever the slot is.
- **Things live in slots** of agents or things (`place(on, slot)`); a room holds only frames a
  person placed. A thing's room pose is its owner's placement composed with the slot's: moving
  the owner moves what sits in it.
- **Fit is geometry, never names.** A thing's footprint (none: unchecked). A robot's move of a
  thing into a slot it does not fit is held, saying both sizes. A report of where something is
  is only flagged (`misfit`, `crowded`), never refused.
- **Only things sit in slots**, one per slot. A tip rack is a thing like a holder: `tips:
  Annotated[TipRack, At("opentrons.tips")]`. How many tips are left in it is the robot app's own
  state.
- **Last known, not truth.** Places are reports; anyone may correct one (`place`). A robot that
  finds a thing elsewhere fails, as today.
- **Taught routes.** How a mover carries a thing from one slot instance to another ("this
  stainer's `in`", not every stainer's): `TaughtRoute(mover, from, to, handle, conditions,
  points, taught_at)`, one per direction. `handle` is the app's own (a trajectory name): handed
  back when the route is used. Teaching is the app's action: `route: Annotated[Teaching,
  StateRequirement(...)] -> Taught(handle, points)`, recorded only when its task completes.
  `points` are poses in the mover's frame, drawn in the room; the requirements are what its
  state must hold to use the route, tested in the forecast.
  A robot that carries by way of its gripper asks in three parts: out of the source until it is
  clear of it, on to where it enters the target, and in. It keeps those two points with its
  trajectory: between them it needs neither slot's lock (Part 6c).
- **Routes go stale by themselves**: older than the placement of the mover, of either slot's
  owner or of what one of them stands on (a rack's bench), or than either slot's pose, a route no
  longer counts until it is taught again. What carries all three moved none of them apart.
- **Taught per route, not per slot**: two reachable ends say nothing about the way between them.
- **Reach** (optional): what a mover could reach in theory, in its own frame, at its grip point:
  `app.reach(Shell("92 cm", inner="20 cm"), pose=Pose(y="15 cm"))` for an arm, an `Extent` for a
  gantry. Outside it is impossible, inside only maybe: it never stands in for a route. A slot
  whose whole box is outside (5 cm of margin, frames are placed by hand), or in another room, is
  forecast as "can't reach" instead of "teach", and not offered for teaching. A fresh taught route
  wins over it. Unset, unplaced or being moved: unchecked. No safety zone.
- **People** carry along any route in their room, untaught.
- **Hand-off zones** are slots that routes of two movers share. Nothing to declare.

## Part 4: Declaring things, slots and routes

Code declares what it needs over its own dependencies; whoever runs it binds the agents; routes
bind themselves when they are used.

```python
@app.declare(app="opentrons")
class Opentrons(Protocol):
    # a slot of that name taking this; a family: rack[0], rack[1], …
    sample: Annotated[Slot, Extent("128 mm", "15 mm", "86 mm")]
    rack: Annotated[Slots, Extent("3 cm", "8 cm", "3 cm")]

    def run_protocol(self, protocol: str) -> None: ...


@app.declare(app="microscope")
class Microscope(Protocol):
    stage: Annotated[Slot, Extent("128 mm", "15 mm", "86 mm")]
    motion: Lock  # while a run has it, nothing else moves the stage

    def to_load_position(self) -> None: ...


@app.declare(app="arm")
class Arm(Protocol):
    def carry(self, thing: Thing, route: Trajectory) -> None: ...


@thing(label="holder", source=Vendor("Thorlabs", "SBS-H1"), footprint=SBS_PLATE)
class Holder(Thing):
    """SBS holder for four slides"""


# reference: a scene blok of <Printable file=...> parts
@thing(label="bench", reference="bench_reference")
class Bench(Thing):
    holder: Annotated[Slot, Pose(y="90 cm"), sbs_seat()]  # demanded at binding


@app.workflow
def image(
    opentrons: Opentrons,
    microscope: Microscope,
    arm: Arm,
    bench: Bench,
    holder: Annotated[Holder, At("bench.holder")],
    to_deck: Annotated[Trajectory, Route("arm", "bench.holder", "opentrons.sample")],
    to_stage: Annotated[
        Trajectory, Route("arm", "opentrons.sample", "microscope.stage")
    ],
    back: Annotated[Trajectory, Route("arm", "microscope.stage", "bench.holder")],
) -> None:
    arm.carry(holder, to_deck)
    opentrons.run_protocol("stain")
    with holder.moving:  # nobody else fetches it in between
        with microscope.motion:
            microscope.to_load_position()
            arm.carry(holder, to_stage)
        ...  # image it
        with microscope.motion:
            microscope.to_load_position()
            arm.carry(holder, back)
```

On the arm's app, carrying is an ordinary action, which says itself what it moves:

```python
@app.action(locks=["motion"])
def carry(thing: Thing, route: Trajectory, speed: int = 30) -> None:
    with route.moving(thing):
        run_trajectory(route.handle, speed)
```

- **A thing design is what must hold**, not how it looks (the real one's look is its own): its
  slots, demanded at binding; its footprint; `Vendor(...)`; a `reference` scene blok of the app,
  one way to make it, its parts `<Printable file=...>` (CAD assets). Bound by name at assign;
  without one, createThing (`madeFrom`, its slots) makes one. `declare_thing(...)` without a class.
- **Slots in protocols and things.** A `Slot` attribute demands a slot of that name, at least
  that big; `Slots` a family. A thing's carries its pose in the thing's frame. Checked at binding.
- **A person picks who a place is on.** A dependency whose slots are asked for, a thing, and
  whatever a route or an `At` names (its mover too) is exactly one agent, chosen by whoever starts
  the run, never found by itself (`auto_resolvable`): any free microscope will do to image a dish,
  but not when the dish stands on one of them and the arm was taught the way to it. takt stores it so
  whatever was declared. Schedules and triggers are chosen for once, with the rule (`dependencies`):
  nobody can be asked when they fire. Such a rule is pinned to its implementation, and refused while
  somebody is still to be chosen.
- **Places** are `'<dependency>.<slot>'` or `'self.<slot>'`. **`At`** says where a thing must be.
  Unmet holds the task with what to do ("Put holder 3 in bench 1.holder."), with any `mustConfirm` person who has not accepted. It
  runs once nothing is missing, or when its caller approves it anyway.
- **Teaching is setup.** A `Route` parameter is never a form field, but a run does not start before
  the bound mover was taught it: an assign with a route untaught, stale or out of reach is refused
  ("It cannot start yet. Teach arm microscope.stage → opentrons.sample."), also a planned one, a
  schedule's or a trigger's, and also for a route of a workflow it calls. The dry run says so first
  (`missing`, not `satisfied`) and offers to teach it. A person as the mover needs no teaching.
  `Route(..., optional=True)` lets the run start without: that move then waits if it is reached.
- **Bound late.** A move binds its route: the bound mover's taught route between the bound slots,
  its conditions the server can see (a neighbouring slot empty), its handle. What passes by itself
  holds that move only, and so does a route that went stale since the run was assigned. A resumed run replays moves it finished and binds only those it had not started.
- **`with route.moving(thing)` is the move**, and the robot opens it, in its own action, so nothing
  is read off a signature. On entry the thing sets off; on exit it is placed
  at `to`; on an exception, or when the task ends without saying, it is unsure. It takes the
  thing's `moving` lock and both slots, and waits for all three (Part 6c). `route.stayed()`
  (optional) says the thing never left the slot it was in (the grip failed): it is there, not
  unsure. A robot with a gripper slot can split it: `taking` and `putting` (Part 6c).
- **A workflow moves nothing itself.** It hands the thing to the robot (`arm.carry(holder,
  to_stage)`): handing it over is what lets the robot move it.
- **What the robot is handed is ready.** The workflow sends names (`holder`, `bench.holder →
  opentrons.sample`); the server fills in the thing and the taught route, and holds the task until
  the route is usable, as for any argument that is not there yet. `thing: Plate` limits a robot
  to things labelled as `Plate` is. Nothing else follows from the two arguments: more than one
  thing, further arguments and a stop halfway are the robot's business.
- **A route given and never moved along** is flagged on the task: the server cannot know where the
  thing is.
- **`MultiRoute`** for moves that depend on the data: `Route("arm", "opentrons.sample",
  "opentrons.rack[*]")`, used as `arm.carry(holder, racks[i])`. Which place is mostly nobody's business: `racks.free()` is
  the first one nothing is in or on its way to, that the thing fits and the arm was taught, and
  `racks.of(holder)` the way from wherever the holder is in the rack. The server picks when the arm
  sets off, one move at a time, so no two get the same; with none free the move waits ("Clear a
  place in opentrons.rack."). The forecast gives coverage ("taught
  8 of 12"). One place taught is enough to start, as only the run knows which it uses; `racks[i]` to
  one that is not taught waits.
- **A person instead of the mover**: bind the mover's dependency to a person at assign, or take a
  held carry over ("Do it myself", `takeOver`): that move, or whatever the run still asks of that
  robot. Only for oneself, in one's own run (or as a coordinator), and not where a person cannot
  stand in: `manual=False`, or a dependency whose state or slots the workflow uses. The run keeps
  who was planned (`dependencies`); who stepped in is beside it (`takenOver`). The person needs no
  taught route, but `reachable_when` holds them too. A person has no code to open the block: starting the
  task opens it, completing it confirms the thing is at `to`, declining it leaves it unsure. The workflow needs no change.
- **Conditions.** On the mover's own state (gripper mounted): `state_requires` on its move,
  tested by the mover; what a route was taught with (`Teaching`) holds the move until it is so. On a slot owner's state (stage at its load position): the workflow calls
  the owner first; holding it there through the move is a lock on the owner (Part 6c).
- **`splitAcrossRooms`** on every task: its agent, bound dependencies and booked agents are placed
  in more than one room. Flagged, never refused.

## Part 5: Protocols

- **`perform` stays generic** (RFC-1): a protocol as a rekuest action would leak its name past
  blinding and copy a versioned mikro document into rekuest.
- **A protocol declares its things in mikro**: `setup_need` becomes thing slots with the same
  optional design ("vibratome", "blade adapter: print this"). The plan dialog binds them; rekuest
  gets `perform(protocol)` plus bookings, and sees references only.
- **A protocol that becomes code is an action**: the robot app's action declares its things
  (Part 4) and may carry an opaque reference to the mikro protocol it carries out.
- **mikro:** `Setup.thing` (an agent id); `SetupHours`, `SetupBlock` move to the thing's profile;
  `category` becomes its `label`. A one-off job makes a thing and profile per setup and links
  existing bookings.

## Part 6: People

A person's agent (`HUMAN`) gets a profile like anything else: their hours, their blocks.

- **Booking a person asks them; the answer is advisory.** `REQUESTED`, then `ACCEPTED` or
  `DECLINED` (with a reason); things are not asked. Your own time is accepted at once; a
  coordinator may book people as accepted (rosters). People forget and do not show up, so an answer
  never gates: at its time the task runs. Unanswered and declined are flags; at the reminder, those
  who have not answered are reminded again.
- **`mustConfirm` is the only hold:** such a booking holds the task at its time unless accepted.
- **What happened is recorded at completion** (a `meet`'s organizer; `perform`'s event in mikro).
  No reliability scores.
- **Overdue is flagged, never failed.** Only a person ends a person's task.
- **Who is chosen is the planner's call**, from whatever knows training (mikro, lok); rekuest does
  not match people.
- **Meetings:** `meet(title, agenda?)`, a person's builtin, on the organizer's agent: attendees are
  person bookings, the room a thing booking. The organizer completes it, optionally with `notes`.
  Work occupying people *and* things (a surgery) is a `perform` or an app's task.
- **External busy time is pushed, never fetched:** an app acting for the person (ICS, Graph,
  Google) sends `setBusy(resource, source, window, spans)`, replacing that source's blocks in the
  window. Start and end only; others see "busy".

## Tasks stay one future

`assign` raises at once or returns a task that ends exactly once. Everything else is waiting, seen
as events.

| rekuest | asyncio |
|---|---|
| refused at assign (`NOW_ONLY`, no permission) | raises before any `await` |
| `not_before` | `await asyncio.sleep(until)` |
| a booking | a `Semaphore(capacity)` taken ahead, for a span |
| answers, reminders, reschedule, overdue, moves | events: `async for` sees them |
| `HELD` (`mustConfirm`, a trigger's hold) | waiting on a lock; the caller may time out |
| completed / failed / cancelled | returns / raises / `CancelledError` |

Neither a booking nor an attendee ends a task.

## Part 6b: Movable agents

- **Frame and pose.** A person places an agent's frame in a room (its placement); only a frame is
  placed by people. Re-placing a frame invalidates what hangs off it: its slots' taught routes.
  A movable agent (`App(..., movable=True)`) also has a pose within its frame, which only the
  agent itself sets.
- **The agent reports, the server stores.** An action takes its body as an injected parameter
  (`body: Body`, never a port): `body.update_pose(pose)`, or `with body.moving(to=pose):`
  (moving, then placed; unsure on an exception). It goes over the agent protocol (`POSE`, with
  the task that caused it), to a server that says it reads it (`Init.features`). The server never
  writes a movable agent's pose, so it never shows one the agent does not believe. It keeps the
  latest pose and the task that set it.
- **No built-in `set_pose`.** An agent that can be moved on request (it may need to re-orient)
  declares its own action for it; Orkestrator offers it only then. A frame moves freely.
- **Every move calls the moved object's agent.** Things: the server's builtin
  `place`, or their mover's report (`PLACEMENT`), under its `moving` lock. Agents: their own `POSE`. A carried holder and the robot
  carrying it each report only themselves; the room composes them.
- **Slot poses hang off the frame only**, never off a movable agent's pose: a pose is a contract.
  A mobile robot's tray or gripper is an anchor-only slot: it carries what sits in it, drawn
  with the robot, never a route's end. Parts moving inside an agent are its scene blok's,
  driven by its state, never the room's.
- **Routes depend on frames only.** A movable mover's route goes stale when a frame is re-placed
  (or a slot re-posed), never because it drove: where it stands when a move starts is its own
  business.
- **One space.** A robot moves within the space its frame is in. Overlay spaces may come later.
- **How often it reports is the robot's choice.** Later the backend may set a rate limit that
  tells it how often to send.
- **Range** (optional): where its pose may go within its frame. A rail's is the device's, declared
  (`app.range(...)`); a free-driving robot's depends on the room, so a person sets it on the
  placement. With a reach, what it could reach is its range widened by its reach. Unset: unchecked.
- **Re-placing a frame** makes the things in its slots unsure: they need validating (a person
  confirms or corrects each), and its taught routes go stale. Only a device's frame: a bench or
  a rack carries its things along.

## Part 6c: Locks

Two tasks of one agent already never use the same hardware at once: an action names the agent's
locks it needs (`locks=["motion"]`, or through its state), and the agent takes them, in one order,
for that task. Two things are missing: a thing has no such lock, and no lock lasts across calls or
for another agent's sake (the stage must stay put while the arm reaches in).

- **An agent owns its locks; others ask.** For a thing the server is the agent, and what sits in a
  slot is the server's record too: it grants a thing's `moving` and any slot itself. Every other
  lock it passes on to its agent.
- **A lock is permission, never a position.** It says who may move the thing; `PLACEMENT` and
  `place` say where it is.
- **Only where the code says so.** No lock follows from a signature. A robot's action takes them at
  `with route.moving(thing)`: the thing's `moving`, that of whatever stands on it (a rack's
  plates), the source slot and the target slot.
- **A slot's lock is access, not occupancy.** It says who may reach into the slot; what is in it
  is the thing's place. So whoever wants a slot waits while somebody reaches in, and only then is
  it checked that the thing is in the source and nothing in the target. A task asks for the slots
  of its route and its agent's own (`self.gripper`); locking a full slot only to work on what is
  in it (a pipette) cannot be asked for yet.
- **A slot can bring its owner's locks**: `app.slot("stage", pose=..., reachable_when=[AT_LOAD],
  locks=["motion"])`. Whoever reaches into it has the microscope's `motion` too, so the stage
  stays. Its pose is looked at before that is asked for, and again once it is had. Who runs on
  that agent itself, or under a task of its that has the lock, need not ask.
- **What is in the way is waited for**, not refused: a full target, a thing that is not where the
  route starts, or unsure, a stage that is not at its pose. The task says what to do ("Clear
  scope.stage: holder 2 is in it.") and goes on once it is done. It keeps no lock of another agent
  meanwhile: that agent may be what clears it. Refused is only what nobody can see to: a slot that
  does not exist, an agent that lends no locks.
- **A gripper is a slot** of the robot, at an `anchor`: it moves with it, and no route ends there.
  A robot that declares one can carry in two steps: `with route.taking(thing, into="gripper")`
  takes the thing, the source and the gripper, and gives the source back when the thing is in the
  gripper; `with route.putting(thing)` takes the target, and gives everything back when it is
  there. The thing is in one slot all along, its `moving` is the task's all along. `moving` is the
  default: it has the target before it grips. `putting` may have to wait with the thing in the
  gripper. Both belong to one action: a task that fails with the thing in
  its gripper leaves it unsure, last seen there.
- **Keyed by dependency.** A workflow names a lock as it names a place: `'<dependency>.<lock>'`
  (`microscope.motion`), resolved over what the run is bound to. In a robot's action `moving` names
  what the task was handed. A task can ask for nothing else.

```
REQUEST_LOCKS    task 981: [holder 3 / moving, microscope 1 / slot "stage"]
LOCK             task 981 has them
REQUEST_UNLOCK   on leaving the block
UNLOCK
```

- **All or none.** The server grants its own locks together, in one transaction, or the task waits
  with none of them, in the order they were asked.
- **An agent's lock is asked for** (`REQUEST_LOCK`): the agent queues it with its own tasks and
  answers with `LOCK`, naming the task that has it, so its own controls and background work wait
  too. These cannot be granted together: the server asks one after the other,
  in one order over all agents. `motion: Lock` in a protocol demands the lock, `with
  microscope.motion:` has it for the block, `with locked(microscope.motion, stainer.door):` several.
- **An agent's own use is its own business.** It reports no lock its own tasks take: the server
  knows which locks an action needs and which tasks run. Only a task that has to wait says so, and
  for what. `LOCK` and `UNLOCK` are answers to a request (older agents' reports are still read).
- **A task runs under the locks of those that called it.** An assign says which; the agent lets it
  pass. Calls of one run that need the same lock still take turns.
- **A run keeps a thing** with `with holder.moving:`, also while it is stained or imaged: no other
  run fetches it in between. What it calls and hands the thing to borrows the lock, one after the
  other: two robots sent for the same holder take turns, and the lock goes back to the run, not to
  who waits outside it. Each move still checks that the thing is where it starts. While nobody is
  moving it, a person may still say where it is.
- **Circles.** A robot takes its own locks first and the thing's inside its action, so moves alone
  never wait in a circle. A workflow that keeps a lock while it calls can: the server sees who
  waits for whom and asks a person, and fails neither run, since one may be halfway.
- **Released only on word of the agent.** On leaving the block; when a caller crashed, once every
  task under the lock was reported ended by its agent. A task the server ended by itself (an
  interrupt nobody confirmed, an agent that never came back) keeps its locks until that agent or
  a person says it stopped: the arm may still be inside. Never by time, never on a lost
  connection. An agent that restarted is told on `INIT` which locks others still have.
- **Breaking a lock stops its task first**: it is interrupted, and the lock goes once it ended, or
  once a person confirms that nothing moves. So a person who puts the holder back themselves is
  asked "The arm is moving this. Stop it and set the place?"; their place then stands, and a late
  report of the arm's is refused. The user whose run it is may break it, and a coordinator.
- **A move that failed halfway asks a person.** Its robot reported a failure and left the one thing
  it moved somewhere on the way: the carry is `HELD` (`kind: "move"`, told on its parent and root
  too), also under auto-mode, and is no agent's any more; the robot's locks go, the run keeps its
  own. The run's user or a coordinator answers with `settleMove`: `THERE` (they put it in the
  target: the carry is completed; only where it returns nothing), `AGAIN` (they put it back in the
  source: the robot gets the move once more, as a child of the carry that ends for it, along the
  route as it is taught now) or `GIVE_UP` (it fails as reported). A failure before anything moved,
  a robot that was lost, and a run that is being stopped end it as ever.
- **Unsure holds.** A thing whose place is unsure meets no `At` and sets off on no move, nor does one
  that is not in the route's source slot, until a person says where it is.
- **Who has it is shown**: on the thing, the slot and the agent, and a waiting task says for whom.
- **An agent that takes requests says so** when it connects. Demanding a lock of one that does not
  is refused at binding, with that reason.
- **No safety device.** Locks order software. They replace no emergency stop, light curtain or
  collision check of the robot.
- Booking is the plan, a lock is who has it now.

## Part 7: Later

- **Thing state:** `set(patch)`, held by the server (the thing has no process to hold it), with
  history; `state_requires` on a thing, checked by takt, which serves it ("holder 3 /place ==
  stage").
- **Moving agents' poses from state** (Part 3).
- **Booking a thing from a running task's arguments**, if bound dependencies prove too early.
- **Chains through hand-off zones**: a route of several movers, found over taught routes.
- **Observed places**: a placement says whether it was reported, observed (a barcode) or carried
  by hand.
- **Whichever instrument is free**: of two microscopes the mover was taught the way to, the run takes
  the free one, as `racks.free()` does a place, and keeps it for the way back.
- **Teach what is missing**: a workflow's untaught or stale routes one after the other, once a bench
  was moved; maybe only confirmed by driving them.

## Roles

- Booking things and requesting people: any member. Booking people as accepted, or planning work
  on someone else's agent: `rekuest_coordinator`.
- Things, profiles, hours, blocks, rooms: `rekuest_coordinator`. An agent's slots come
  with its app.

## Versioning

Additive: `THING`, profiles, `place`, thing dependencies, booking answers, slots,
`At`, routes, lock requests. Removed before any release used them: labels filling slots (`fill`,
`empty`, `filled`, `place_requires=`), room slots, slot parameters, a
design's `model`/`print`, Phase 7's `@requires(...)` and `room:` places, a `carry` known by its
signature. Breaking: removing
mikro's `SetupHours`/`SetupBlock` and `category`, and the booking's own pair once nothing books by
pair. When, and whether as majors, is the maintainer's decision.

## Open

- Does an organizer see why an attendee declined, or only that they did?
- Which calendar connector first (ICS is simplest)?
- Set-up/tear-down time around a booking (20 min between confocal users)?
- Which reported poses a run's history keeps: all, or where each move started and ended? For
  now only the latest is kept.
- Keeping a holder while it is imaged, between a run's moves: nothing stops another run from
  fetching it, unless its slot's owner is locked.
- Containment: does `At(holder, "opentrons.sample")` hold when the holder sits in an adapter in
  that slot?
- Out of scope, as the robot's or mikro's state: volumes, counts of consumables, wells.
- Partial capacity (2 of an incubator's 6 places) for one task?

## Phases

1. Profiles (`Resource`), blocks, `Booking.resource`, references through `link`; `agent` required,
   one profile per agent. **Built.**
2. Availability: hours, blocks, capacity in `first_free` and the booking flags. **Built.**
3. `THING` agents: identity, the client, `place`, kind lists in takt and Python, their own list in
   Orkestrator; spots. **Built.**
4. Thing dependencies with designs; binding at assign; `splitAcrossRooms`; create from a design.
   **Built** (server, `@thing` in arkitekt-spec).
5. People: answers, `mustConfirm`, `meet`, `setBusy` and a first connector. **Built**, but not
   the connector.
6. mikro: protocol thing slots, `Setup.thing`, the migration job, hours and blocks moved. Slots
   and `Setup.thing` **built**; the job and the move are not.
7. Slots with extents on agents and things (`app.slot`, thing designs),
   `place(on, slot)`, footprints and fit, `at` with its hold. **Built.**
8. Slots in protocols and families, `At` on parameters,
   taught routes and their staleness, `Route`/`MultiRoute` bound late, the
   forecast. **Built.**
9. Reach: declared, in the forecast and the Teach offer, drawn when placing. **Built**
   (not released).
10. Movable agents (Part 6b), with range. **Built** (not released), not yet run with a robot.
11. Anchors and `reachable_when`. **Built** (not released, but `Anchor` in bsx 7.6), not yet run
    with a robot. A run's Space blok does not follow anchors yet, only the room page does.
12. Names and routes filled in before a task is sent, and taking over a held move. **Built** (not
    released).
13. Things' and slots' locks, granted by the server (`REQUEST_LOCKS`); `route.moving(thing)` in the
    robot's action, or `taking` and `putting` by way of its gripper; unsure holds; breaking a
    lock. **Built** (not released), run with the pretend arm, not yet with a robot.
    A run keeping a thing (`holder.moving`), its robots borrowing it. **Built** (not released).
    The workflow's own move (`depart`, `arrive`, `unsure`) is gone. Slots bring locks, what is in
    the way is waited for, and a move that failed halfway asks a person. **Built** (not released).
14. Agents' locks for others (`REQUEST_LOCK`), running under a caller's locks, circles. **Built**
    with 13; one carry by a real robot comes before either is released.
15. Part 7, as workflows need it.
