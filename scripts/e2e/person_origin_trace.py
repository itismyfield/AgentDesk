import json
import re
import sys


def trace(graph):
    states, next_step, first = {}, {}, None
    for line in graph.splitlines():
        edge = re.fullmatch(r'(-?\d+) -> (-?\d+) \[label="(\w+)".*\];', line)
        if edge:
            source, target, action = edge.groups()
            if source in next_step:
                raise ValueError("not a single path")
            next_step[source] = (target, action)
        node = re.fullmatch(r'(-?\d+) \[label=("(?:\\.|[^"\\])*")(.*)\];?', line)
        if node:
            key, label, style = node.groups()
            fields = {}
            for assignment in json.loads(label).splitlines():
                name, value = assignment.removeprefix("/\\ ").split(" = ")
                fields[name] = (json.loads("[" + value[2:-2] + "]")
                                if value.startswith("<<") else int(value))
            states[key] = fields
            if "filled" in style:
                if first is not None:
                    raise ValueError("more than one initial state")
                first = key
    path, key, action = [], first, "Init"
    while key is not None:
        path.append({"step": action, **states.pop(key)})
        key, action = next_step.pop(key, (None, None))
    if not path or states or next_step:
        raise ValueError("incomplete TLC path")
    return "[\n  " + ",\n  ".join(json.dumps(s, separators=(",", ":")) for s in path) + "\n]\n"


if __name__ == "__main__":
    sys.stdout.write(trace(sys.stdin.read()))
