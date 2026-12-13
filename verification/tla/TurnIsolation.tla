------------------------- MODULE TurnIsolation -------------------------
\* Compare A alone with A interleaved with arbitrary B operations.
\* Both tenants reuse the same session and turn token.
CONSTANT Fault
VARIABLES solo, shared
Tenants == {"A", "B"}
Blank == [active |-> FALSE, stopped |-> FALSE, pending |-> FALSE,
          text |-> "", inbox |-> ""]
Init == solo = Blank /\ shared = [t \in Tenants |-> Blank]
Ops == {"register", "cancel", "publish", "inject", "drop"}
Apply(r, t, op) ==
    CASE op = "register" /\ ~r.active ->
             [r EXCEPT !.active = TRUE, !.stopped = r.pending]
      [] op = "cancel" -> IF r.active THEN [r EXCEPT !.stopped = TRUE]
                           ELSE [r EXCEPT !.pending = TRUE]
      [] op = "publish" /\ r.active -> [r EXCEPT !.text = t]
      [] op = "inject" /\ r.active -> [r EXCEPT !.inbox = t]
      [] op = "drop" /\ r.active -> [Blank EXCEPT !.pending = r.pending]
      [] OTHER -> r
Step(t, op) ==
    LET slot == IF Fault = op THEN "A" ELSE t IN
    /\ solo' = IF t = "A" THEN Apply(solo, t, op) ELSE solo
    /\ shared' = [shared EXCEPT ![slot] = Apply(@, t, op)]
Next == \E t \in Tenants, op \in Ops : Step(t, op)
Spec == Init /\ [][Next]_<<solo, shared>>
SameTurn == solo = shared["A"]
=============================================================================
