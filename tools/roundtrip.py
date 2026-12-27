"""Send random valid values of every generated type through its codec, and see that nothing gets lost.

    python3 -I tools/roundtrip.py build/roundtrip [SEED]

The output types also get members and enum values that this version does not know, as from a newer server.
"""

import json
from pathlib import Path
import random
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import generate as g

ROUNDS = 12


class Values:
    def __init__(self, schema: g.Schema, seed: int) -> None:
        self.s, self.r = schema, random.Random(seed)

    def text(self) -> str:
        return "".join(self.r.choice(["a", "B", "7", " ", '"', "\\", "é", "😀", "\n", "$x", "/", "\u2028"]) for _ in range(self.r.randrange(6)))

    def any(self, depth: int = 0) -> object:
        kinds = [self.text(), self.r.randrange(-9, 9), 1.5, True] + ([] if depth > 1 else [[self.any(depth + 1)], {"k": self.any(depth + 1)}, {}, []])
        return self.r.choice(kinds)

    def of(self, p: dict, required: bool = True) -> object:
        r = self.r
        if "$ref" in p:
            return self.object(self.s.shared[p["$ref"]])
        if "anyOf" in p:
            some = g.options(p)
            if any("properties" in o or "$ref" in o for o in some) and r.random() < 0.8:
                some = [o for o in some if "properties" in o or "$ref" in o]
            return self.of(r.choice(some))
        if "enum" in p:
            return "from-the-future" if self.open and len(p["enum"]) > 1 and "NaN" not in p["enum"] and isinstance(p["enum"][0], str) and r.random() < 0.1 else r.choice(p["enum"])
        match p.get("type"):
            case None:
                return self.any()
            case "null":
                return None
            case "string":
                return self.text()
            case "boolean":
                return r.random() < 0.5
            case "integer":
                return r.choice([0, 1, 9_007_199_254_740_991, 42])
            case "number":
                return r.choice([0, 1.25, 45000, 1e-7])
            case "array":
                return [self.of(p["items"]) for _ in range(r.randrange(3))]
            case "object" if "properties" in p:
                return self.object(p)
            case "object":
                extra = p.get("additionalProperties")
                return {f"key {i}": self.of(extra) if isinstance(extra, dict) and extra else self.any() for i in range(r.randrange(3))}
        raise AssertionError(p)

    def object(self, d: dict) -> object:
        if "anyOf" in d:
            return self.of(d)
        out = {k: self.of(p) for k, p in d.get("properties", {}).items() if k in d.get("required", []) or self.r.random() < 0.5}
        if d.get("additionalProperties") is True and self.open:
            for i in range(self.r.randrange(3)):
                out[f"new{i}"] = self.any()
        items = list(out.items())
        self.r.shuffle(items)
        return dict(items)


def bare(v: object) -> object:
    """Without what is `null` or an empty list: some types write that for what was not there."""
    if isinstance(v, dict):
        return {k: bare(x) for k, x in v.items() if x is not None and x != []}
    return [bare(x) for x in v] if isinstance(v, list) else v


def main() -> int:
    seed = int(sys.argv[2]) if len(sys.argv) > 2 else 1
    cases = []
    for prefix, schema in (("", g.MCP), ("native.", g.RPC)):
        values = Values(schema, seed)
        for name, (kind, d, output) in schema.types.items():
            values.open = output and kind != "enum"
            cases += [(prefix + name, values.object(d) if kind != "enum" else values.r.choice([*d["enum"], "new"])) for _ in range(ROUNDS)]
    lines = "".join(f"{n}\t{json.dumps(v, ensure_ascii=False)}\n" for n, v in cases)
    out = subprocess.run([sys.argv[1]], input=lines.encode(), stdout=subprocess.PIPE, check=True).stdout.decode()
    bad = 0
    answers = out.split("\n")[:-1]
    assert len(answers) == len(cases), (len(answers), len(cases))
    for (name, sent), got in zip(cases, answers):
        if got.startswith("error") or bare(json.loads(got)) != bare(sent):
            bad += 1
            if bad <= 5:
                print(f"{name}\n  sent {json.dumps(sent, ensure_ascii=False)}\n  got  {got}")
    print(f"roundtrip: {len(cases) - bad} of {len(cases)} values unchanged (seed {seed})")
    return bool(bad)


if __name__ == "__main__":
    raise SystemExit(main())
