---------------------------- MODULE OwnerDevice ----------------------------
EXTENDS WorkspaceGates
\* A and B use the same public session and device name. Only the authenticated
\* tenant distinguishes slots. A turn and a socket each have two incarnations.
CONSTANT Fault
VARIABLES slots, event
vars == <<slots, event>>
Tenants == {"A", "B"}
None == [owner |-> "-", turn |-> 0, socket |-> 0]
Idle == [last |-> "idle", caller |-> "-", allowed |-> None, used |-> None]
Initial == [turn |-> 1, phase |-> "live", socket |-> 1, online |-> TRUE,
            picked |-> None, grant |-> None, running |-> None]
Init == slots = [t \in Tenants |-> Initial] /\ event = Idle

\* grant is the specification's history variable, never a dispatch guard.
\* Only explicit selection mints it. Keep picked even across revocation to
\* test a delayed caller retaining an old handle, not just prompt cleanup.
Update(t, row) == slots' = [slots EXCEPT ![t] = row] /\ event' = Idle
Select(t) ==
    LET r == slots[t]
        binding == [owner |-> t, turn |-> r.turn, socket |-> r.socket]
    IN /\ r.phase = "live" /\ r.online
       /\ Update(t, [r EXCEPT !.picked = binding, !.grant = binding])

Revoke(t, row) == Update(t, [row EXCEPT !.grant = None])
Expire(t) ==
    /\ slots[t].online
    /\ Revoke(t, [slots[t] EXCEPT !.online = FALSE])
Replace(t) ==
    /\ slots[t].socket = 1
    /\ Revoke(t, [slots[t] EXCEPT !.socket = 2, !.online = TRUE])
Cancel(t) ==
    /\ slots[t].phase = "live"
    /\ Revoke(t, [slots[t] EXCEPT !.phase = "cancelled"])
EndTurn(t) ==
    /\ slots[t].phase # "ended"
    /\ Revoke(t, [slots[t] EXCEPT !.phase = "ended"])
NewTurn(t) ==
    /\ slots[t].turn = 1
    /\ Revoke(t, [slots[t] EXCEPT !.turn = 2, !.phase = "live"])

\* The use point is authorization to enqueue, not a previous list/lookup.
Dispatch(t) ==
    LET r == slots[t]
        owner == IF Fault = "tenant" THEN "A" ELSE t
        link == slots[owner]
        route == [owner |-> owner, turn |-> r.turn, socket |-> link.socket]
        turnPin == IF link.picked = None THEN Fault = "implicit"
                   ELSE link.picked.turn = r.turn \/ Fault = "inherit"
        socketPin == IF link.picked = None THEN Fault = "implicit"
                     ELSE link.picked.socket = link.socket \/ Fault = "name"
        permitted == (r.phase = "live" \/ Fault = r.phase) /\ (link.online \/ Fault = "expired")
    IN /\ r.running = None
       /\ WsBound(turnPin, socketPin, permitted)
       /\ slots' = [slots EXCEPT ![t].running = route]
       /\ event' = [last |-> "Dispatch", caller |-> t, allowed |-> r.grant, used |-> route]

\* Revocation prevents a new dispatch, not completion of an authorized call.
Finish(t) ==
    LET r == slots[t]
        witness == t = "A" /\ r.running.turn = 2 /\ r.running.socket = 2
                   /\ r.phase = "cancelled" /\ slots["B"].running # None
    IN /\ r.running # None
       /\ slots' = [slots EXCEPT ![t].running = None]
       /\ event' = IF witness THEN [Idle EXCEPT !.last = "FinishAfterCancel"] ELSE Idle

Next == \E t \in Tenants : Select(t) \/ Expire(t) \/ Replace(t) \/ Cancel(t)
                         \/ EndTurn(t) \/ NewTurn(t) \/ Dispatch(t) \/ Finish(t)
Spec == Init /\ [][Next]_vars
OwnerDispatchAuthorized == event.used = event.allowed
NoOwnerWitness == event.last # "FinishAfterCancel"
=============================================================================
