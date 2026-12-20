"""Offline checker for Proposal 0014, global positive fragment v1.

This consumes the two files independently of luna. It never imports a strategy.
"""
from dataclasses import dataclass
from pathlib import Path
import argparse
import json
import struct


class Rejected(ValueError):
    pass


def require(ok, reason):
    if not ok:
        raise Rejected(reason)


@dataclass(frozen=True)
class Judgment:
    canonical_task: bytes
    body: int
    upper: int
    used_assumptions: tuple[int, ...]
    used_theorems: tuple[int, ...] = ()


MAX_BYTES = 1 << 20


def replay(task: bytes, proof: bytes) -> Judgment:
    """Default budgets only. Exact record lengths are checked before parsing."""
    require(len(task) + len(proof) <= MAX_BYTES, "budget")
    require(len(task) >= 20 and task[:4] == b"MMT1", "task header")
    n, facts, body, upper = struct.unpack_from("<4I", task, 4)
    require(n <= 65536 and facts <= 32768, "budget")
    end = 20 + 12 * n
    require(len(task) == end + 8 * facts, "task framing")
    require(proof.startswith(b"MMP1" + task), "task binding")
    start = 8 + len(task)
    require(len(proof) >= start, "proof header")
    size, = struct.unpack_from("<I", proof, start - 4)
    require(0 < size <= 65536 and len(proof) == start + 12 * size, "proof framing")

    # A term is a symbol with a tuple of already resolved child objects.
    # Intern by object identity, so neither hashing nor matching expands trees.
    @dataclass(eq=False)
    class Term:
        tag: int
        args: tuple
        height: int
        closed: bool

    table = {}

    def make(tag, *args):
        key = (tag, args)
        if key not in table:
            children = () if tag < 2 else args
            height = 1 + max((x.height for x in children), default=0)
            require(height <= 4096 and len(table) < 65536, "budget")
            table[key] = Term(tag, args, height, tag != 1 and all(x.closed for x in children))
        return table[key]

    def at(seq, i):
        require(i < len(seq), "reference")
        return seq[i]

    nodes = []
    for tag, a, b in struct.iter_unpack("<3I", task[20:end]):
        require(tag <= 3 and (tag == 3 or not b) and (tag != 1 or not a), "node")
        if tag == 0:
            item = make(tag, a)
        elif tag == 1:
            item = make(tag)
        elif tag == 2:
            item = make(tag, at(nodes, a))
        else:
            item = make(tag, at(nodes, a), at(nodes, b))
        nodes.append(item)
        require(len(table) == len(nodes), "duplicate node")

    def closed(i):
        node = at(nodes, i)
        require(node.closed, "open pattern")
        return node

    root, bound = at(nodes, body), closed(upper)
    premises = [(closed(a), closed(b)) for a, b in struct.iter_unpack("<2I", task[end:])]
    rows = []
    for index, (op, a, b) in enumerate(struct.iter_unpack("<3I", proof[start:])):
        require((op == 3) == (index == size - 1), "park position")
        require(op == 2 or b == 0, "padding")
        if op == 0:
            left, right = at(premises, a)
            rows.append((left, right, 1 << a))
        elif op == 1:
            rows.append((closed(a), closed(a), 0))
        elif op == 2:
            x, y, first = at(rows, a)
            u, v, second = at(rows, b)
            require(y is v, "upper")
            rows.append((make(3, x, u), y, first | second))
        elif op == 3:
            left, right, used = at(rows, a)
            require(right is bound, "goal upper")
            # Demand-driven traversal, with an explicit stack for deep DAGs.
            memo = {}
            pending = [root]
            while pending:
                term = pending[-1]
                if term in memo:
                    pending.pop()
                elif term.closed:
                    memo[term] = term
                elif term.tag == 1:
                    memo[term] = bound
                else:
                    missing = [x for x in term.args if x not in memo]
                    if missing:
                        pending.extend(missing)
                    else:
                        memo[term] = make(term.tag, *(memo[x] for x in term.args))
            require(left is memo[root], "goal body")
            deps = tuple(i for i in range(facts) if used & (1 << i))
            return Judgment(task, body, upper, deps)
        else:
            raise Rejected("opcode")
    raise Rejected("missing park")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("task", type=Path)
    parser.add_argument("certificate", type=Path)
    args = parser.parse_args()
    try:
        with args.task.open("rb") as source, args.certificate.open("rb") as cert:
            task = source.read(MAX_BYTES + 1)
            result = replay(task, cert.read(max(0, MAX_BYTES + 1 - len(task))))
    except (OSError, Rejected) as error:
        parser.exit(1, f"rejected: {error}\n")
    print(json.dumps(dict(body=result.body, upper=result.upper,
                          used_assumptions=result.used_assumptions,
                          used_theorems=result.used_theorems)))


if __name__ == "__main__":
    main()
