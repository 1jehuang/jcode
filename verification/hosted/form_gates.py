# Generated from verification/hosted/form/Gates.form. Do not edit.
import z3 as z


def git(eligible, same_command, same_address):
    return z.And(eligible, same_command, same_address)


def bound(turn_pin, target_pin, guard):
    return z.And(turn_pin, target_pin, guard)
