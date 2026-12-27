"""Generate the types, codecs and calls of T3 Code's tools, and those of its native RPC.

    python3 -I tools/generate.py [--check]
    python3 -I tools/generate.py --fetch URL    (reads an MCP token from stdin)

`schema/mcp_tools.json` is what a real server lists (`tools/list`); `--fetch` takes it again. `schema/native.json` is
written by hand after upstream's contracts, which have no JSON Schema. Every object, enum and union in them gets a
type with a codec of its own:

- Input types leave out what is not set. Output types write it as `null`, and keep members they do not know in
  `extra`, so that nothing a newer server says gets lost.
- An enum has `Other` for values, and an output union for variants, that this version does not know.

It stops at shapes that its codecs would get wrong.
"""

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PROTOCOL_VERSION = "2025-06-18"
VALUE = "std.json.Value"
BAD = "std.json.Bad"
KEYWORDS = set(
    "as break const continue copy default defer else enum errdefer extern fail fails false fn for fork from "
    "if impl in is layer let linear loop match move mut namespace needs priv provide pub race recur region "
    "requires return scope self service struct test trait true try type unsafe view where while with".split()
)

# --- Schema patches ------------------------------------------------------------------------------
# The server advertises some schemas loosened (`{}` is anything). Where upstream's contract is precise, this restores
# it. Look at them again with every new snapshot.

# `ModelSelectionWire` in packages/contracts/src/modelSelection.ts and `ProviderOptionSelection` in model.ts. What is
# advertised is the lenient decode side (`ModelSelectionSource`, with an old `provider`), or since
# 0.1.16-nightly.6030 the canonical form (`OrchestratorMcpModelSelection`) with `options` flattened to an `object`.
SHARED = {
    "ModelSelection": {
        "type": "object",
        "description": "A model of a provider, with its options.",
        "properties": {
            "instanceId": {"type": "string", "description": "Provider instance id, such as `codex` or `claudeAgent`."},
            "model": {"type": "string", "description": "Model slug of that provider."},
            "options": {"type": "array", "items": {"$ref": "ProviderOptionSelection"},
                        "description": "Model options, as [[orchestrator_capabilities]] lists them."},
        },
        "required": ["instanceId", "model"],
    },
    "ProviderOptionSelection": {
        "type": "object",
        "properties": {"id": {"type": "string"}, "value": {"anyOf": [{"type": "string"}, {"type": "boolean"}]}},
        "required": ["id", "value"],
    },
}
MODEL_SELECTION_KEYS = ({"provider", "instanceId", "model", "options"}, {"instanceId", "model", "options"})
# Advertised as `{}` because newer servers may add values.
OPEN_STRINGS = {
    # `ThreadEnvMode` in packages/contracts/src/environment.ts
    "defaultThreadEnvMode": "`local` or `worktree` (upstream `ThreadEnvMode`).",
    # `EnvironmentMachineKind` in packages/contracts/src/environment.ts
    "machine": "Machine kind such as `laptop` (upstream `EnvironmentMachineKind`).",
}


def patch(node: object) -> object:
    if isinstance(node, list):
        return [patch(n) for n in node]
    if not isinstance(node, dict):
        return node
    props = node.get("properties")
    if isinstance(props, dict) and set(props) in MODEL_SELECTION_KEYS:
        return {"$ref": "ModelSelection"}
    out = {k: patch(v) for k, v in node.items() if k != "properties"}
    if isinstance(props, dict):
        out["properties"] = {
            k: {"type": "string", "description": OPEN_STRINGS[k]} if v == {} and k in OPEN_STRINGS else patch(v)
            for k, v in props.items()
        }
    return out


# --- Names ---------------------------------------------------------------------------------------

# Enums get the name of their first place. These, by their values, have a better one.
ENUM_NAMES = {
    ("approval-required", "auto-accept-edits", "auto", "full-access"): "RuntimeMode",
    ("read-only", "approval-required", "auto-accept-edits", "auto", "full-access"): "Access",
    ("default", "plan"): "InteractionMode",
    ("local", "worktree"): "ThreadEnvMode",
    ("user", "agent", "system"): "Actor",
    ("web", "mobile", "mcp", "provider", "server"): "CreationSource",
    ("idle", "preparing", "queued", "starting", "running", "waiting", "completed", "interrupted", "failed", "cancelled", "rolled_back"): "ThreadStatus",
    ("preparing", "queued", "starting", "running", "waiting", "completed", "interrupted", "failed", "cancelled", "rolled_back"): "RunStatus",
    ("gray", "red", "orange", "amber", "yellow", "lime", "green", "emerald", "teal", "cyan", "sky", "blue", "indigo", "violet",
     "purple", "fuchsia", "pink", "rose"): "IconColor",
    ("accept", "acceptForSession", "acceptAlways", "decline", "cancel"): "ApprovalDecision",
    ("pending", "resolved", "expired", "cancelled"): "RuntimeRequestStatus",
    ("active", "archive"): "ShellLocation",
}


def snake(s: str) -> str:
    return re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", s.lstrip("_$")).replace("-", "_").lower()


def pascal(s: str) -> str:
    return "".join(p[:1].upper() + p[1:] for p in re.split(r"[_\-/.$: ]+", s) if p)


def ident(s: str) -> str:
    s = snake(s)
    return f"r#{s}" if s in KEYWORDS else s


def q(s: str) -> str:
    return json.dumps(s, ensure_ascii=False).replace("$", "$$")


def doc(text: str | None, indent: str = "") -> str:
    return f"{indent}/// {' '.join(text.split())}\n" if text else ""


def base(tool: str) -> str:
    """`t3_thread_launch` -> `ThreadLaunch`."""
    return "".join(p.capitalize() for p in tool.removeprefix("t3_").split("_"))


def canon(d: object) -> str:
    """A schema without its texts and limits, to find equal ones."""
    def strip(n: object, names: bool = False) -> object:
        if isinstance(n, dict):
            return {k: strip(v, k == "properties" and not names) for k, v in n.items() if names or k not in (
                "description", "minimum", "maximum", "exclusiveMinimum", "minItems", "maxItems", "minLength", "maxLength", "title")}
        return [strip(x) for x in n] if isinstance(n, list) else n
    return json.dumps(strip(d), sort_keys=True)


# --- Types ---------------------------------------------------------------------------------------

class Schema:
    """One generated file: its root types, and what they contain."""

    def __init__(self, namespace: str, roots: dict[str, dict], shared: dict[str, dict]) -> None:
        self.ns, self.shared = namespace, shared | roots
        self.types: dict[str, tuple[str, dict, bool]] = {}  # name -> (kind, schema, output?)
        self.known: dict[str, str] = {}  # equal schema -> name
        self.queue: list[tuple[str, dict]] = []
        for name, d in [*shared.items(), *roots.items()]:
            if "anyOf" in d:
                self.types[name] = ("union", d, True)
                continue
            self.known.setdefault(canon(d), name)
            self.types[name] = ("struct", d, self.is_output(d))
            self.queue.append((name, d))
        while self.queue:  # level by level, so that a type gets its shortest name
            name, d = self.queue.pop(0)
            for key, p in d.get("properties", {}).items():
                self.type_of(p, name + pascal(key))

    @staticmethod
    def is_output(d: dict) -> bool:
        return d.get("additionalProperties") is True

    def add(self, kind: str, name: str, d: dict, output: bool) -> str:
        known = self.known.get(kind + canon(d) if kind != "struct" else canon(d))
        if known:
            return known
        assert name not in self.types, name
        self.known[kind + canon(d) if kind != "struct" else canon(d)] = name
        self.types[name] = (kind, d, output)
        if kind == "struct":
            self.queue.append((name, d))
        return name

    def enum(self, values: list[str], place: str) -> str:
        name = ENUM_NAMES.get(tuple(values), place)
        return self.add("enum", name, {"enum": values}, True)

    def type_of(self, p: dict, place: str) -> str:
        """The Blood type of a value that is not null; names what it contains."""
        if "$ref" in p:
            return p["$ref"]
        if "anyOf" in p:
            return self.union(options(p), place)
        if "enum" in p:
            values = p["enum"]
            if all(isinstance(v, bool) for v in values):
                return "bool"
            if all(isinstance(v, int) for v in values):
                return "i64"
            assert all(isinstance(v, str) for v in values), (place, p)
            return "str" if len(values) == 1 else self.enum(values, place)
        match p.get("type"):
            case None:
                assert not set(p) - {"description"}, (place, p)
                return VALUE
            case "string":
                return "str"
            case "boolean":
                return "bool"
            case "integer":
                return "i64"
            case "number":
                return "f64"
            case "array":
                return f"Vec<{self.type_of(p['items'], place + 'Item')}>"
            case "object":
                if p.get("properties"):
                    return self.add("struct", place, p, self.is_output(p))
                extra = p.get("additionalProperties")
                return f"std.Map<str, {self.type_of(extra, place + 'Value')}>" if isinstance(extra, dict) and extra else VALUE
        raise AssertionError((place, p))

    def union(self, all_: list[dict], place: str) -> str:
        some = [o for o in all_ if o.get("type") != "null"]
        if len(some) == 1:
            return self.type_of(some[0], place)
        kinds = {o.get("type") for o in some}
        objects = [o for o in some if o.get("properties") or "$ref" in o]
        if not objects:
            if kinds == {"string"}:  # an enum, or any other text
                return "str"
            if kinds == {"integer"}:
                return "i64"
            if kinds == {"number", "string"} and {"NaN", "Infinity"} <= {v for o in some for v in o.get("enum", [])}:
                return "t3.wire.Number"  # JSON has no such numbers
            assert kinds <= {"string", "boolean", "integer"}, (place, some)
            return "t3.wire.Scalar"
        assert len(objects) + (kinds >= {"string"}) == len(some), (place, some)
        # What is left of a newer server's variants is `Other` here.
        rest = [o for o in objects if len(objects) > 2 and list(o.get("properties", {}).values()) == [{"type": "string"}]
                and next(iter(o["properties"])) == self.tag([x for x in objects if x is not o])]
        objects = [o for o in objects if o not in rest]
        some = [o for o in some if o not in rest]
        for i, o in enumerate(objects):
            if "$ref" not in o:
                self.type_of(o, place + self.variant(o, objects, i))
        return self.add("union", place, {"anyOf": some}, any(self.is_output(o) for o in objects))

    def tag(self, objects: list[dict]) -> str | None:
        """The member that tells the objects of a union apart."""
        objects = [self.shared[o["$ref"]] if "$ref" in o else o for o in objects]
        for key in objects[0]["properties"]:
            seen = [v for o in objects for v in o["properties"].get(key, {}).get("enum", [None])]
            if None not in seen and len(seen) == len(set(seen)) and all(key in o.get("required", []) for o in objects):
                return key
        return None

    def variant(self, o: dict, objects: list[dict], i: int) -> str:
        key = self.tag(objects)
        if key:
            values = o["properties"][key]["enum"]
            return pascal(values[0]) if len(values) == 1 else f"Variant{i + 1}"
        return f"Variant{i + 1 + 1 if len(objects) < 3 else i + 1}"


def options(p: dict) -> list[dict]:
    """The members of an `anyOf`, however nested."""
    out = []
    for o in p["anyOf"]:
        out += options(o) if "anyOf" in o else [o]
    return out


def nullable(p: dict) -> bool:
    return "anyOf" in p and any(o.get("type") == "null" for o in options(p))


def described(p: dict) -> str | None:
    if p.get("description") or "anyOf" not in p:
        return p.get("description")
    return next((d for o in p["anyOf"] if "type" not in o or o["type"] == "string" for d in [described(o)] if d), None)


# --- Structs -------------------------------------------------------------------------------------

class Field:
    def __init__(self, s: Schema, owner: str, key: str, p: dict, required: bool, output: bool) -> None:
        self.key, self.name, self.doc, self.type = key, ident(key), described(p), s.type_of(p, owner + pascal(key))
        self.local = "f_" + snake(key)
        null = nullable(p)
        if required and not null:
            self.kind = "plain"
        elif p.get("default") == []:
            self.kind = "list"
        elif output or required:
            self.kind = "null"  # written as `null` when it is not there
        else:
            self.kind = "patch" if null else "opt"
        self.full = {"plain": self.type, "list": self.type, "patch": f"std.FieldPatch<{self.type}>"}.get(self.kind, f"Option<{self.type}>")

    def decl(self) -> str:
        default = {"opt": " = .None", "null": " = .None", "patch": " = .Unchanged", "list": " = Vec.new()"}.get(self.kind, "")
        return f"{doc(self.doc, '    ')}    pub {self.name}: {self.full}{default}\n"

    def init(self) -> str:
        if self.kind in ("patch", "list"):
            return f"        let {self.local}: {self.full} = {'.Unchanged' if self.kind == 'patch' else 'Vec.new()'}\n"
        return f"        let {self.local}: Option<{self.type}> = .None\n"

    def read(self) -> str:
        return f".Some(p.decode<{self.type}>()?)" if self.kind == "plain" else f"p.decode<{self.full}>()?"

    def write(self) -> str:
        call = {"opt": "field_opt", "patch": "field_patch"}.get(self.kind, "field")
        return f"        t3.wire.{call}(mut out, mut at, mut first, {q(self.key)}, x.{self.name})\n"


def impl(name: str, to_json: str, from_json: str) -> str:
    return (
        f"impl std.Json for {name} {{\n"
        f"    fn to_json(x: Self, mut out: [u8], mut at: u64) {{\n{to_json}    }}\n"
        f"    fn from_json(bytes: [u8], mut at: u64) -> {name} fails {{ {BAD} }} {{ std.Json.from_json_at(bytes, mut at, 0)? }}\n"
        f"    fn from_json_at(bytes: [u8], mut at: u64, _depth: u64) -> {name} fails {{ {BAD} }} {{\n{from_json}    }}\n"
        f"    fn absent() -> {name} fails {{ {BAD} }} {{ fail t3.wire.missing({q(name)}) }}\n"
        "}\n\n"
    )


SPAN = """        let start = std.json.skip_ws(bytes, at)
        let end = start
        std.json.skip_value(bytes, mut end)?
        let raw = bytes[start..end]
"""


def struct(s: Schema, name: str, d: dict, output: bool) -> str:
    props, required = d.get("properties", {}), set(d.get("required", []))
    consts = {k: p["enum"][0] for k, p in props.items()
              if p.get("type") == "string" and len(p.get("enum", [])) == 1 and k in required and (not output or k in s.tags.get(name, ()))}
    fields = [Field(s, name, k, p, k in required, output) for k, p in props.items() if k not in consts]
    keep = output
    out = doc(d.get("description")) + f"@derive(std.Eq)\npub struct {name} {{\n" + "".join(f.decl() for f in fields)
    out += "    /// Members that this version does not know.\n    pub extra: Vec<(str, std.json.Value)> = Vec.new()\n" if keep else ""
    out += "}\n\n"
    write = f"        let {'first' if fields or consts or keep else '_first'} = true\n        std.json.put(mut out, mut at, \"{{\")\n"
    write += "".join(f"        t3.wire.field(mut out, mut at, mut first, {q(k)}, {q(c)})\n" for k, c in consts.items())
    write += "".join(f.write() for f in fields)
    write += "        t3.wire.extra(mut out, mut at, mut first, x.extra)\n" if keep else ""
    write += "        std.json.put(mut out, mut at, \"}\")\n"
    body = SPAN + "".join(f"        t3.wire.expect(raw, {q(k)}, {q(c)})?\n" for k, c in consts.items())
    body += "        let p = std.json.Pull.new(raw)\n" + "".join(f.init() for f in fields)
    body += "        let extra: Vec<(str, std.json.Value)> = Vec.new()\n" if keep else ""
    body += "        p.enter_object()?\n        while p.next_field_key()? is .Some(k) {\n            "
    arms = [f"if std.json.key_eq(k, {q(f.key)}) {{ {f.local} = {f.read()} }}" for f in fields]
    arms += [f"if std.json.key_eq(k, {q(k)}) {{ p.skip_value()? }}" for k in consts] if keep else []
    arms.append("{\n                let name = std.json.key_str(k)?\n                extra.push((name, p.decode<std.json.Value>()?))\n            }"
                if keep else "{ p.skip_value()? }")
    body += "\n            else ".join(arms) + "\n        }\n"
    done = []
    for f in fields:
        if f.kind == "plain":
            body += f"        let .Some(v_{snake(f.key)}) = move {f.local} else {{ fail t3.wire.missing({q(f.key)}) }}\n"
            done.append(f"{f.name}: move v_{snake(f.key)}")
        else:
            done.append(f"{f.name}: move {f.local}")
    body += f"        at = end\n        {name} {{ {', '.join(done + (['extra: move extra'] if keep else []))} }}\n"
    return out + impl(name, write, body)


# --- Enums and unions ----------------------------------------------------------------------------

def enum(name: str, d: dict) -> str:
    values = d["enum"]
    names = [{"Other": "OtherOne"}.get(pascal(v), pascal(v)) for v in values]
    out = f"@derive(std.Eq, std.Show)\npub enum {name} {{\n" + "".join(f"    {n}\n" for n in names)
    out += "    /// A value that this version does not know.\n    Other(str)\n}\n\n"
    out += f"pub fn {name}.as_str(x: {name}) -> str {{\n    match x {{\n" + "".join(f"        .{n} => {q(v)}\n" for n, v in zip(names, values))
    out += "        .Other(v) => v.clone()\n    }\n}\n\n"
    out += f"/// Any text is one: `Other`, if it is none of the known ones.\npub fn {name}.of(text: str) -> {name} {{\n    match text {{\n"
    out += "".join(f"        {q(v)} => .{n},\n" for n, v in zip(names, values)) + "        _ => .Other(text.clone()),\n    }\n}\n\n"
    return out + impl(name, f"        std.json.put_str(mut out, mut at, {name}.as_str(x))\n",
                      f"        let s: str = std.Json.from_json_at(bytes, mut at, 0)?\n        {name}.of(s)\n")


def union(s: Schema, name: str, d: dict, output: bool) -> str:
    objects = [o for o in d["anyOf"] if o.get("properties") or "$ref" in o]
    text = len(objects) < len(d["anyOf"])
    key = s.tag(objects) if len(objects) > 1 else None
    rows = []
    for i, o in enumerate(objects):
        t = o.get("$ref") or s.known[canon(o)]
        real = s.shared[t] if "$ref" in o else o
        if key:
            values = real["properties"][key]["enum"]
            short = pascal(values[0]) if len(values) == 1 else "Compare" if "equals" in values else f"Variant{i + 1}"
        else:
            values = []
            short = pascal(next(k for k in real["properties"] if k in real["required"]))
        rows.append((short, t, values, set(real["required"])))
    out = doc(d.get("description")) + f"@derive(std.Eq)\npub enum {name} {{\n" + ("    Text(str)\n" if text else "")
    out += "".join(f"    {v}({t})\n" for v, t, _, _ in rows)
    out += f"    /// {'One of a kind' if key else 'Something'} that this version does not know.\n    Other({VALUE})\n" if output else ""
    out += "}\n\n"
    write = "        match x {\n" + "".join(f"            .{v}(v) => std.Json.to_json(v, mut out, mut at)\n"
                                             for v in (["Text"] if text else []) + [r[0] for r in rows] + (["Other"] if output else [])) + "        }\n"
    body = SPAN + "        at = end\n"
    if text:
        body += "        if raw[0] == '\"' { return .Text(t3.wire.decode<str>(raw)?) }\n"
    if key:
        body += f"        let tag = t3.wire.tag(raw, {q(key)})? ?? fail t3.wire.missing({q(key)})\n        match tag {{\n"
        body += "".join(f"            {' | '.join(q(c) for c in values)} => .{v}(t3.wire.decode<{t}>(raw)?),\n" for v, t, values, _ in rows)
        known = " or ".join(c for _, _, values, _ in rows for c in values)
        body += (f"            _ => .Other(t3.wire.decode<{VALUE}>(raw)?),\n" if output else
                 f"            _ => fail t3.wire.unexpected({q(key)}, {q(known)}),\n") + "        }\n"
    else:
        for v, t, _, need in rows:
            (first,) = need  # tells it apart from the others
            body += f"        if t3.wire.has(raw, {q(first)})? {{ return .{v}(t3.wire.decode<{t}>(raw)?) }}\n"
        body += f"        .Other(t3.wire.decode<{VALUE}>(raw)?)\n" if output else f"        fail t3.wire.unexpected({q(name)}, {q(' or '.join(min(r[3]) for r in rows))})\n"
    return out + impl(name, write, body)


HEAD = "/// Generated by `tools/generate.py`; do not edit.\nnamespace {ns}\n\n"


def schema(s: Schema, about: str) -> str:
    # The tags that unions tell their members apart by: these need no field.
    s.tags = {}
    for kind, d, _ in s.types.values():
        if kind == "union":
            objects = [o for o in d["anyOf"] if o.get("properties") or "$ref" in o]
            if len(objects) > 1 and (key := s.tag(objects)):
                for o in objects:
                    s.tags.setdefault(o.get("$ref") or s.known[canon(o)], set()).add(key)
    out = about + HEAD.format(ns=s.ns)
    for name, (kind, d, output) in s.types.items():
        out += struct(s, name, d, output) if kind == "struct" else enum(name, d) if kind == "enum" else union(s, name, d, output)
    return out.rstrip() + "\n"


# --- Tools ---------------------------------------------------------------------------------------

SNAPSHOT = json.loads((ROOT / "schema/mcp_tools.json").read_text())
TOOLS = SNAPSHOT["tools"]
NATIVE = json.loads((ROOT / "schema/native.json").read_text())


HINT = {"type": "boolean"}
# A tool as `tools/list` gives it (MCP 2025-06-18, `Tool` and `ToolAnnotations`).
TOOL_INFO = {
    "type": "object", "additionalProperties": True, "description": "A tool as the server lists it.", "required": ["name", "inputSchema"], "properties": {
        "name": {"type": "string"}, "title": {"type": "string"}, "description": {"type": "string"}, "inputSchema": {}, "outputSchema": {},
        "annotations": {"type": "object", "additionalProperties": True, "properties": {k: HINT for k in ("readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint")}},
    },
}


def tool_roots() -> dict[str, dict]:
    out = {"ToolInfo": TOOL_INFO}
    for t in TOOLS:
        out[base(t["name"]) + "Input"] = patch(t["inputSchema"])
        if t.get("outputSchema"):
            out[base(t["name"]) + "Output"] = patch(t["outputSchema"])
    return out


def tools() -> str:
    out = "/// The tools as calls: `client.call(t3.thread_list(t3.ThreadListInput {}))?`.\n" + HEAD.format(ns="t3")
    rows = []
    for t in TOOLS:
        name = t["name"]
        only = bool((t.get("annotations") or {}).get("readOnlyHint", False))
        result = base(name) + "Output" if t.get("outputSchema") else VALUE
        first = (t.get("description") or "").strip().split("\n")[0].replace("`", "'")
        first = re.split(r"(?<=[.!?]) ", first)[0]
        out += f"/// `{name}`{' (read-only)' if only else ''}: {first}\npub fn {ident(name.removeprefix('t3_'))}(params: {base(name)}Input) -> Call<{result}> {{\n"
        out += f"    Call<{result}> {{ tool: {q(name)}, arguments: std.json.encode(params), read_only: {str(only).lower()} }}\n}}\n\n"
        rows.append(f"    KnownTool {{ name: {q(name)}, read_only: {str(only).lower()} }}\n")
    info = SNAPSHOT["serverInfo"]
    out += f"/// The version of {info['name']} whose tools these are.\npub const TOOLS_VERSION: str = {q(info['version'])}\n\n"
    return out + "/// Every tool this version has a call for, by name.\npub fn known_tools() -> Vec<KnownTool> { [\n" + "".join(r.rstrip("\n") + ",\n" for r in rows) + "] }\n"


MCP = Schema("t3", tool_roots(), SHARED)
RPC = Schema("t3.native", NATIVE["types"], {})


def roundtrip() -> str:
    names = [(n, f"t3.{n}") for n in MCP.types] + [(f"native.{n}", f"t3.native.{n}") for n in RPC.types]
    out = "/// Re-encodes `Type<TAB>json` lines, for `tools/roundtrip.py`.\n" + HEAD.format(ns="t3.examples.roundtrip")
    out += f"priv fn again<T: std.Json>(json: str) -> str fails {{ {BAD} }} {{ std.json.encode(std.json.decode<T>(json)?) }}\n\n"
    out += f"priv fn convert(name: str, json: str) -> str fails {{ {BAD} }} {{\n    match name {{\n" + "".join(f"        {q(n)} => again<{t}>(json)?,\n" for n, t in names)
    out += f"        _ => fail {BAD} {{ at: 0, field: .None, expected: \"a type name\", found: .Str }}\n    }}\n}}\n\n"
    return out + """pub fn main() needs { std.sys.Stdio } fails { std.sys.IoError, Malformed } {
    let input = std.bytes.Bytes.new()
    while std.sys.Stdio.read_in(mut input)? > 0 {}
    let text = input.to_str()?
    let out = std.bytes.Bytes.new()
    for line in text.lines() {
        let tab = line.find("\\t") ?? 0
        let r = try { convert(line[0..tab].clone(), line[tab + 1..line.len()].clone())? } catch { e => "error: ${e.format()}" }
        out.push_str(r)
        out.push_byte('\\n')
    }
    std.sys.Stdio.write_out(out)?
}
"""


def fetch(url: str) -> None:
    """Take the snapshot again from a running server."""
    import urllib.request

    token = sys.stdin.readline().strip()
    session = {}

    def post(message: dict) -> dict | None:
        headers = {"authorization": f"Bearer {token}", "accept": "application/json, text/event-stream", "content-type": "application/json", **session}
        with urllib.request.urlopen(urllib.request.Request(f"{url.rstrip('/')}/mcp", json.dumps(message).encode(), headers), timeout=30) as r:
            if sid := r.headers.get("mcp-session-id"):
                session.update({"mcp-session-id": sid, "mcp-protocol-version": PROTOCOL_VERSION})
            text = r.read().decode()
            if "text/event-stream" in r.headers.get("content-type", ""):
                text = "".join(line.removeprefix("data:").strip() for line in text.splitlines() if line.startswith("data:"))
        return json.loads(text) if text.strip() else None

    hello = post({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name": "t3client-blood-codegen", "version": "1"}}})
    post({"jsonrpc": "2.0", "method": "notifications/initialized"})
    tools, cursor = [], None
    while True:
        page = post({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"cursor": cursor} if cursor else {}})["result"]
        tools += page["tools"]
        cursor = page.get("nextCursor")
        if not cursor:
            break
    snapshot = {"serverInfo": hello["result"]["serverInfo"], "tools": sorted(tools, key=lambda t: t["name"])}
    (ROOT / "schema/mcp_tools.json").write_text(json.dumps(snapshot, indent=1, ensure_ascii=False) + "\n")
    print(f"{len(tools)} tools from {snapshot['serverInfo']}; now run this without --fetch")


def main() -> int:
    if "--fetch" in sys.argv:
        fetch(sys.argv[sys.argv.index("--fetch") + 1])
        return 0
    files = {
        "schema.blood": schema(MCP, "/// Types and JSON codecs of T3 Code's MCP tools.\n"),
        "tools.blood": tools(),
        "native_schema.blood": schema(RPC, "/// Types and JSON codecs of T3 Code's native RPC, as far as this library uses them.\n"),
        "examples/roundtrip.blood": roundtrip(),
    }
    stale = [n for n, text in files.items() if not (ROOT / n).exists() or (ROOT / n).read_text() != text]
    if "--check" in sys.argv:
        print("stale: " + ", ".join(stale) if stale else "up to date")
        return bool(stale)
    for n in stale:
        (ROOT / n).write_text(files[n])
    print({n: t.count("\n") for n, t in files.items()})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
