"""Synthesize three nibble tables and check the UTF-8 recognizer in proposal 0008."""

from functools import cache
from itertools import combinations, product


BOUNDARY = (0, 0, 0)
NIBBLES = range(16)
PAIR = 0x80


def advance(state, x):
    """Reference DFA from RFC 3629 section 4. None is the rejecting sink."""
    if state is None:
        return None
    remaining, low, high = state
    if remaining:
        if low <= x <= high:
            return BOUNDARY if remaining == 1 else (remaining - 1, 0x80, 0xBF)
        return None
    if x < 0x80:
        return BOUNDARY
    if 0xC2 <= x <= 0xDF:
        return (1, 0x80, 0xBF)
    if 0xE0 <= x <= 0xEF:
        return (2, 0xA0 if x == 0xE0 else 0x80, 0x9F if x == 0xED else 0xBF)
    if 0xF0 <= x <= 0xF4:
        return (3, 0x90 if x == 0xF0 else 0x80, 0x8F if x == 0xF4 else 0xBF)
    return None


def pair_class(p, x):
    """Classify an adjacent pair. A continuation at p needs older context."""
    if 0x80 <= p <= 0xBF:
        return PAIR if 0x80 <= x <= 0xBF else 0
    if p < 0x80:
        # Invalid leads are charged to the next pair, including the EOF sentinel.
        return int(0x80 <= x <= 0xBF)
    return int(advance(advance(BOUNDARY, p), x) is None)


def axis_classes(points, axis):
    # Equal slices are interchangeable in every maximal Cartesian product.
    groups = {}
    for i in NIBBLES:
        key = frozenset(p[:axis] + p[axis + 1:] for p in points if p[axis] == i)
        if key:
            groups.setdefault(key, []).append(i)
    return list(groups.values())


def subsets(groups):
    for size in range(1, len(groups) + 1):
        for selection in combinations(groups, size):
            yield tuple(i for group in selection for i in group)


def minimum_cover(points):
    """Enumerate all maximal boxes, then solve exact minimum set cover."""
    boxes = []
    for a, c in product(subsets(axis_classes(points, 0)), subsets(axis_classes(points, 2))):
        b = [j for j in NIBBLES if all((i, j, k) in points for i, k in product(a, c))]
        if b:
            boxes.append(frozenset(product(a, b, c)))
    maximal = [s for s in boxes if not any(s < t for t in boxes)]
    options = {p: [s for s in maximal if p in s] for p in points}

    @cache
    def cover(rest):
        if not rest:
            return ()
        p = min(rest, key=lambda x: (len(options[x]), x))
        return min(((s,) + cover(rest - s) for s in options[p]), key=len)

    return cover(points)


def synthesize():
    grid = list(product(NIBBLES, repeat=3))
    labels = {(a, b, c): pair_class(16 * a + b, 16 * c) for a, b, c in grid}
    errors = frozenset(p for p in grid if labels[p] == 1)
    boxes = minimum_cover(errors)
    # Independent lower bound. No error box can contain two of these cells.
    witness = [
        (0, 2, 8), (12, 2, 0), (12, 1, 8), (14, 13, 10),
        (14, 0, 9), (15, 0, 8), (15, 4, 10),
    ]
    assert set(witness) <= errors and len(boxes) == len(witness) == 7
    for u, v in combinations(witness, 2):
        assert any(p not in errors for p in product(*zip(u, v)))

    pair = frozenset(p for p in grid if labels[p] == PAIR)
    tables = [[0] * 16 for _ in range(3)]
    for bit, box in enumerate((*boxes, pair)):
        for p in box:
            for table, i in zip(tables, p):
                table[i] |= 1 << bit
    a, b, c = tables

    def lookup(p, x):
        return a[p >> 4] & b[p & 15] & c[x >> 4]

    for p, x in product(range(256), repeat=2):
        flags = lookup(p, x)
        assert ((flags & PAIR) | int(bool(flags & 127))) == pair_class(p, x)
    for name, table in zip(("prev_hi", "prev_lo", "curr_hi"), tables):
        print(name, bytes(table).hex(" "))
    return lookup


def check_language(lookup):
    def step(state, x):
        if state is None:
            return None
        prev, older_four, expect_pair = state
        if lookup(prev, x) != (PAIR if expect_pair else 0):
            return None
        return (x, prev >= 0xF0, prev >= 0xE0 or older_four)

    start = (BOUNDARY, (0, False, False))
    seen = {start}
    todo = [start]
    while todo:
        ref, fast = todo.pop()
        # A virtual ASCII byte closes the pending pair, without an actual load.
        assert (ref == BOUNDARY) == (step(fast, 0) is not None)
        for x in range(256):
            target = (advance(ref, x), step(fast, x))
            if target not in seen:
                seen.add(target)
                todo.append(target)
    print(len(seen), "reachable product states,", 256 * len(seen), "transitions, EOF checked")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O to enable verification.")
    check_language(synthesize())
