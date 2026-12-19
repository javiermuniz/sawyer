#!/usr/bin/env python3
"""Write the bounded module of a TLC search that starts with fixed steps.

Some states have no seed in the runtime model: for example a question at the
client, because no host of the runtime model holds its answer. A search from
such a state starts at a seed that the runtime model has. It takes the fixed
steps of a prefix action first, and these steps do not use the depth. Each
step is a real action of the model, so each visited state is reachable.

usage: prefixed.py <module name> <import line> <depth> <name> <seed> <prefix action> <length>

The module has the action `bounded<name>`: the action `init<seed>` of the
protocol, with <depth> steps left after the prefix. Its step is
`boundedStep`: step `i` of the prefix is `<prefix action>(i)`. Append the
output to a copy of the protocol module. See specs/bounded.py of the runtime
for a search from a seed with no prefix.
"""
import sys


def module(name, imported, depth, seed_name, seed, prefix, length):
    return (
        "module %s {\n  %s\n  var left:int\n  var done:int\n"
        "  action bounded%s = all {init%s,left'=%d,done'=0}\n"
        "  action boundedStep = if(done<%s) all {%s(done),done'=done+1,left'=left}\n"
        "    else all {left>0,step,left'=left-1,done'=done}\n}\n"
        % (name, imported, seed_name, seed, depth, length, prefix)
    )


if __name__ == "__main__":
    if len(sys.argv) != 8:
        sys.exit(__doc__)
    sys.stdout.write(module(sys.argv[1], sys.argv[2], int(sys.argv[3]), *sys.argv[4:]))
