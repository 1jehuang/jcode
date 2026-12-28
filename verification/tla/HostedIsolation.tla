------------------------ MODULE HostedIsolation ------------------------
\* Two principals reuse the same session and worker name. Values are origins.
CONSTANT Fault
VARIABLES worker, live, disk, observed
vars == <<worker, live, disk, observed>>
Tenants == {"A", "B"}
Empty == [t \in Tenants |-> "none"]
Slot(t) == IF Fault = "worker" THEN "A" ELSE t
Init == worker = Empty /\ live = Empty /\ disk = Empty /\ observed = Empty
Attach(t) ==
    /\ worker' = [worker EXCEPT ![Slot(t)] = t]
    /\ UNCHANGED <<live, disk, observed>>
Start(t) ==
    /\ live[t] = "none" /\ disk[t] = "none"
    /\ live' = [live EXCEPT ![t] = t]
    /\ disk' = [disk EXCEPT ![t] = t]
    /\ UNCHANGED <<worker, observed>>
Crash ==
    /\ live' = Empty /\ worker' = Empty
    /\ UNCHANGED <<disk, observed>>
Recover(t) ==
    /\ live[t] = "none"
    /\ \E source \in Tenants :
         /\ disk[source] # "none"
         /\ (Fault = "recovery" \/ disk[source] = t)
         /\ live' = [live EXCEPT ![t] = disk[source]]
    /\ UNCHANGED <<worker, disk, observed>>
Finish(t) ==
    /\ live[t] # "none" /\ worker[Slot(t)] # "none"
    /\ observed' = [observed EXCEPT ![t] = worker[Slot(t)]]
    /\ live' = [live EXCEPT ![t] = "none"]
    /\ disk' = [disk EXCEPT ![t] = "none"]
    /\ UNCHANGED worker
Next == Crash \/ (\E t \in Tenants : Attach(t) \/ Start(t) \/ Recover(t) \/ Finish(t))
Spec == Init /\ [][Next]_vars
NoForeignTurn == \A t \in Tenants : live[t] \in {"none", t} /\ disk[t] \in {"none", t}
NoForeignResult == \A t \in Tenants : observed[t] \in {"none", t}
=============================================================================
