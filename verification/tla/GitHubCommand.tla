-------------------------- MODULE GitHubCommand ----------------------------
EXTENDS WorkspaceGates
\* Both tenants use the same public session. Tickets are unique by origin
\* and generation, but any peer can present any previously issued ticket.
CONSTANT Fault
VARIABLES slots, upload, effect, event
vars == <<slots, upload, effect, event>>
Tenants == {"A", "B"}
\* Trusted broker binding and independent ingress observation. The two
\* dedicated guest addresses do not change owners within this model.
Broker == [A |-> "192.0.2.1", B |-> "192.0.2.2"]
Peers == {"192.0.2.1", "192.0.2.2", "unknown"}
None == [owner |-> "-", turn |-> 0, command |-> 0, guest |-> "-"]
Empty == [ticket |-> None, peer |-> "-"]
Idle == [last |-> "idle", target |-> "-", allowed |-> None, used |-> None]
Initial == [turn |-> 1, phase |-> "live", command |-> 0, open |-> FALSE,
            issued |-> {}, grant |-> None]
Init == /\ slots = [t \in Tenants |-> Initial]
        /\ upload = Empty /\ effect = None /\ event = Idle

\* grant is the reference authorization, never consulted by Lookup. Keep
\* old tickets in issued after revocation so the inputs include replay.
Issue(t, target) ==
    LET r == slots[t]
        id == IF r.command = 0 THEN 1 ELSE 2
        ticket == [owner |-> t, turn |-> r.turn, command |-> id, guest |-> Broker[t]]
    IN /\ r.phase = "live" /\ ~r.open /\ r.command # 2
       /\ target = "verified-private" \/ Fault = target
       /\ slots' = [slots EXCEPT ![t].command = id, ![t].open = TRUE,
                                 ![t].issued = @ \cup {ticket}, ![t].grant = ticket]
       /\ event' = [Idle EXCEPT !.last = "Issue", !.target = target]
       /\ UNCHANGED <<upload, effect>>

Revoke(t, row) ==
    /\ slots' = [slots EXCEPT ![t] = [row EXCEPT !.grant = None]]
    /\ event' = Idle
    /\ UNCHANGED <<upload, effect>>
DropCommand(t) ==
    /\ slots[t].open
    /\ Revoke(t, [slots[t] EXCEPT !.open = FALSE])
Cancel(t) ==
    /\ slots[t].phase = "live"
    /\ Revoke(t, [slots[t] EXCEPT !.phase = "cancelled"])
EndTurn(t) ==
    /\ slots[t].phase # "ended"
    /\ Revoke(t, [slots[t] EXCEPT !.phase = "ended"])
NewTurn(t) ==
    /\ slots[t].turn = 1
    /\ Revoke(t, [slots[t] EXCEPT !.turn = 2, !.phase = "live"])

Lookup(req, postUpload) ==
    LET k == req.ticket
        r == slots[k.owner]
        turnPin == k.turn = r.turn \/ Fault = "turn"
        registered == r.open \/ (postUpload /\ Fault = "post-command")
        eligible == r.phase = "live" \/ (postUpload /\ Fault = "post-turn")
        sameCommand == k.command = r.command \/ Fault = "command"
        sameAddress == k.guest = req.peer \/ Fault = "egress"
    IN WsBound(turnPin, registered, WsGit(eligible, sameCommand, sameAddress))

\* Compare the observed peer and ticket identity to the live grant at each
\* check, not to the current registry state when the network effect ends.
Observe(action, req) ==
    event' = [Idle EXCEPT !.last = action, !.allowed = slots[req.ticket.owner].grant,
                          !.used = [req.ticket EXCEPT !.guest = req.peer]]
BeginUpload(k, ip) ==
    LET req == [ticket |-> k, peer |-> ip]
    IN /\ upload = Empty /\ Lookup(req, FALSE)
       /\ upload' = req /\ Observe("BeginUpload", req)
       /\ UNCHANGED <<slots, effect>>
AbortUpload ==
    /\ upload # Empty /\ upload' = Empty /\ event' = Idle
    /\ UNCHANGED <<slots, effect>>
Forward ==
    /\ upload # Empty /\ effect = None
    /\ Lookup(upload, TRUE)
    /\ effect' = upload.ticket /\ upload' = Empty /\ Observe("Forward", upload)
    /\ UNCHANGED slots
Finish ==
    /\ effect # None
    /\ effect' = None
    /\ event' = IF effect.owner = "A" /\ slots["A"].phase = "ended"
                   /\ upload.ticket.owner = "B"
                THEN [Idle EXCEPT !.last = "FinishAfterEnd"] ELSE Idle
    /\ UNCHANGED <<slots, upload>>

Next == \/ AbortUpload \/ Forward \/ Finish
        \/ \E t \in Tenants :
              \/ DropCommand(t) \/ Cancel(t) \/ EndTurn(t) \/ NewTurn(t)
              \/ \E target \in {"verified-private", "owner", "unverified"} : Issue(t, target)
              \/ \E k \in slots[t].issued, ip \in Peers : BeginUpload(k, ip)
Spec == Init /\ [][Next]_vars
PrivateSandboxOnly == event.last # "Issue" \/ event.target = "verified-private"
GitUseAuthorized == event.used = event.allowed
NoGitWitness == event.last # "FinishAfterEnd"
=============================================================================
