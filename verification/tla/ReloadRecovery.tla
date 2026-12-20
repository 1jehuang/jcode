--------------------------- MODULE ReloadRecovery ---------------------------
EXTENDS Naturals, TLC
CONSTANTS LegacyUpgrade, DropPinGuard, RecoverBeforeStart
VARIABLE s
vars == <<s>>
Modes == {"Local", "Serverless"}
Accounts == {"personal", "work"}
Saved == [a \in Accounts |-> <<a, "opaque-credential">>]
Resolve(mode, defaultServerless) ==
  IF mode = "unspecified"
  THEN IF defaultServerless THEN "Serverless" ELSE "Local"
  ELSE mode

Init == \E mode \in Modes, defaultServerless \in BOOLEAN :
  s = [runtime |-> mode, intended |-> mode, defaultServerless |-> defaultServerless,
       clientVersion |-> IF LegacyUpgrade THEN "Old" ELSE "New",
       daemonVersion |-> "Old", clientGen |-> 0, daemonGen |-> 0,
       clientUp |-> ~RecoverBeforeStart, daemonUp |-> TRUE,
       phase |-> IF RecoverBeforeStart THEN "stopped" ELSE "attached",
       reexecMode |-> "unspecified", expected |-> "work", observed |-> "none",
       available |-> Accounts, saved |-> Saved, turnAccount |-> "none",
       turnRuntime |-> mode, turnPinAvailable |-> TRUE,
       explicitRelaunch |-> FALSE, last |-> "Init"]

RequestReload ==
  /\ s.clientUp /\ s.phase = "attached" /\ s.clientGen < 2
  (* Legacy Local omitted --no-serverless. Startup then applies its default.
     The old process constructs argv BEFORE the new client can correct it. *)
  /\ s' = [s EXCEPT !.phase = "handoff",
         !.reexecMode = IF LegacyUpgrade /\ s.clientVersion = "Old"
                          /\ s.runtime = "Local"
                       THEN "unspecified" ELSE s.runtime,
         !.last = "RequestReload"]

ExecNewClient ==
  /\ s.clientUp /\ s.phase = "handoff" /\ s.clientGen < 2
  /\ s' = [s EXCEPT !.clientVersion = "New", !.clientGen = @ + 1,
         !.runtime = Resolve(s.reexecMode, s.defaultServerless),
         !.phase = "waiting", !.observed = "none", !.last = "ExecNewClient"]

CrashClient ==
  /\ s.clientUp
  /\ s' = [s EXCEPT !.clientUp = FALSE, !.phase = "crashed",
                    !.observed = "none", !.last = "CrashClient"]
RestartClient ==
  /\ ~s.clientUp /\ s.phase = "crashed" /\ s.clientGen < 2
  (* Supervised restart uses durable current mode, not startup's default. *)
  /\ s' = [s EXCEPT !.clientUp = TRUE, !.clientVersion = "New",
                    !.clientGen = @ + 1, !.phase = "waiting",
                    !.last = "RestartClient"]

UpgradeDaemon ==
  /\ s.daemonUp /\ s.daemonVersion = "Old" /\ s.daemonGen < 2
  /\ s' = [s EXCEPT !.daemonVersion = "New", !.daemonGen = @ + 1,
         !.phase = IF s.clientUp /\ s.phase = "attached" THEN "waiting" ELSE @,
         !.observed = "none", !.last = "UpgradeDaemon"]
CrashDaemon ==
  /\ s.daemonUp
  /\ s' = [s EXCEPT !.daemonUp = FALSE, !.observed = "none",
         !.phase = IF s.clientUp /\ s.phase = "attached" THEN "waiting" ELSE @,
         !.last = "CrashDaemon"]
RestartDaemon ==
  /\ ~s.daemonUp /\ s.daemonGen < 2
  /\ s' = [s EXCEPT !.daemonUp = TRUE, !.daemonVersion = "New",
                    !.daemonGen = @ + 1, !.last = "RestartDaemon"]

Reconnect(cg, dg) ==
  /\ s.clientUp /\ s.daemonUp /\ s.phase = "waiting"
  /\ IF cg = s.clientGen /\ dg = s.daemonGen
     THEN s' = [s EXCEPT !.phase = "attached", !.last = "Reconnect"]
     ELSE UNCHANGED s
ObserveAccount(a, cg, dg) ==
  /\ s.clientUp /\ s.phase = "attached"
  /\ IF cg = s.clientGen /\ dg = s.daemonGen
     THEN s' = [s EXCEPT !.observed = a, !.last = "ObserveAccount"]
     ELSE UNCHANGED s
AccountUnavailable(a) ==
  /\ a \in s.available
  /\ s' = [s EXCEPT !.available = @ \ {a}, !.last = "AccountUnavailable"]
RunTurn ==
  /\ s.clientUp /\ s.phase = "attached"
  /\ (s.runtime = "Local" \/ s.daemonUp)
  /\ s.observed \in s.available
  /\ (s.runtime = "Serverless" \/
      (s.expected \in s.available /\ (DropPinGuard \/ s.observed = s.expected)))
  /\ s' = [s EXCEPT !.turnAccount = s.observed, !.turnRuntime = s.runtime,
         !.turnPinAvailable = s.expected \in s.available, !.last = "RunTurn"]

(* Explicit user process relaunch with --no-serverless, NOT ordinary reload,
   NOT transcript/tool stripping, and NOT automatic reversal of Serverless. *)
UserLocalRelaunch ==
  /\ ~s.explicitRelaunch /\ s.clientGen < 2
  /\ s' = [s EXCEPT !.runtime = "Local", !.intended = "Local",
         !.reexecMode = "Local", !.clientVersion = "New", !.clientUp = TRUE,
         !.clientGen = @ + 1, !.phase = "waiting", !.observed = "none",
         !.explicitRelaunch = TRUE, !.last = "UserLocalRelaunch"]

Next == RequestReload \/ ExecNewClient \/ CrashClient \/ RestartClient
        \/ UpgradeDaemon \/ CrashDaemon \/ RestartDaemon \/ UserLocalRelaunch
        \/ RunTurn \/ (\E a \in Accounts : AccountUnavailable(a))
        \/ (\E cg, dg \in 0..2 : Reconnect(cg, dg))
        \/ (\E a \in Accounts \cup {"none"}, cg, dg \in 0..2 :
               ObserveAccount(a, cg, dg))
Spec == Init /\ [][Next]_vars
TypeOK == /\ s.runtime \in Modes /\ s.intended \in Modes
          /\ s.reexecMode \in Modes \cup {"unspecified"}
          /\ s.clientVersion \in {"Old", "New"}
          /\ s.daemonVersion \in {"Old", "New"}
          /\ s.clientGen \in 0..2 /\ s.daemonGen \in 0..2
          /\ s.expected \in Accounts /\ s.observed \in Accounts \cup {"none"}
          /\ s.available \subseteq Accounts
RuntimePreserved == s.runtime = s.intended
SavedAccountsSafe == s.saved = Saved /\ s.expected = "work"
NoWrongAccountTurn == s.turnRuntime = "Local" =>
                        s.turnAccount \in {"none", s.expected}
UnavailablePinBlocksTurn == s.turnRuntime = "Local" => s.turnPinAvailable
=============================================================================
