-------------------------- MODULE WorkspaceGates --------------------------
\* Generated from verification/hosted/form/Gates.form. Do not edit.

WsGit(eligible, same_command, same_address) == eligible /\ same_command /\ same_address

WsBound(turn_pin, target_pin, guard) == turn_pin /\ target_pin /\ guard
============================================================================
