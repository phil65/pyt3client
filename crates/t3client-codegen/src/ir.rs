//! JSON Schemas lowered to the types both generators print.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::names::{self, pascal};
use crate::patch;
use crate::rules::{self, Rule};

/// Which side of a tool call a type belongs to. Inputs and outputs never share a struct: inputs
/// are closed (a mistyped field is an error), outputs keep fields newer servers add.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Input,
    Output,
    /// A patched definition, used on both sides.
    Shared,
}

pub type DeclId = usize;

#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Any,
    Bool,
    Int,
    /// A JSON number; Effect encodes the non-finite ones as strings.
    Number,
    Str,
    StrOrBool,
    IntOrStr,
    List(Box<Ty>),
    Map(Box<Ty>),
    Decl(DeclId),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub wire: String,
    pub ty: Ty,
    pub required: bool,
    pub nullable: bool,
    pub doc: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tag {
    pub wire: String,
    pub values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Struct {
        fields: Vec<Field>,
        /// Set for a variant of a tagged union: the field that tells them apart.
        tag: Option<Tag>,
    },
    /// String literals.
    Enum(Vec<String>),
    /// Objects told apart by a literal field.
    Tagged {
        tag: String,
        variants: Vec<(String, DeclId)>,
        /// Upstream lets anything with the tag through (`{kind: string}` as last member), so a
        /// known variant in an unexpected shape is no error either.
        catch_all: bool,
    },
    /// Types told apart by their shape.
    Untagged(Vec<(String, Ty)>),
}

#[derive(Clone, Debug)]
pub struct Decl {
    pub name: String,
    pub direction: Direction,
    pub doc: Option<String>,
    pub kind: Kind,
}

#[derive(Debug)]
pub struct Tool {
    pub name: String,
    pub constant: String,
    pub description: Option<String>,
    pub read_only: bool,
    pub input: DeclId,
    /// Limits of its arguments.
    pub rules: Vec<Rule>,
    /// `None` when the server advertises no `outputSchema`.
    pub output: Option<DeclId>,
}

#[derive(Debug)]
pub struct Model {
    pub server: (String, String),
    pub decls: Vec<Decl>,
    /// Ids in the order to print them: a type comes after those it uses.
    pub order: Vec<DeclId>,
    pub tools: Vec<Tool>,
}

/// Lower a `tools/list` snapshot.
pub fn lower(snapshot: &Value) -> Model {
    let mut lowering = Lowering::default();
    for (name, schema) in patch::definitions() {
        let id = lowering.object(object(&schema), name, Direction::Shared, None);
        lowering.definitions.insert(name.to_owned(), id);
        lowering.fix_name(id, name);
    }
    let mut tools = Vec::new();
    for tool in snapshot["tools"].as_array().expect("tools") {
        let name = string(tool, "name").expect("tool name");
        let base = names::class_base(&name);
        let input = lowering.top_level(
            &tool["inputSchema"],
            &format!("{base}Input"),
            Direction::Input,
        );
        let output = tool
            .get("outputSchema")
            .filter(|schema| schema.is_object())
            .map(|schema| lowering.top_level(schema, &format!("{base}Output"), Direction::Output));
        tools.push(Tool {
            constant: names::constant(&name),
            description: string(tool, "description"),
            read_only: tool["annotations"]["readOnlyHint"] == Value::Bool(true),
            rules: rules::of(&tool["inputSchema"]),
            input,
            output,
            name,
        });
    }
    let info = &snapshot["serverInfo"];
    let server = (
        string(info, "name").unwrap_or_default(),
        string(info, "version").unwrap_or_default(),
    );
    lowering.finish(server, tools)
}

#[derive(Default)]
struct Lowering {
    decls: Vec<Pending>,
    /// Nested types by structure, so identical ones become one type.
    known: HashMap<String, DeclId>,
    definitions: HashMap<String, DeclId>,
}

struct Pending {
    direction: Direction,
    doc: Option<String>,
    kind: Kind,
    /// Set for top-level types and definitions; their name is given.
    fixed: Option<String>,
    /// Places a nested type occurs at; the shortest one names it.
    candidates: Vec<String>,
}

impl Lowering {
    fn top_level(&mut self, schema: &Value, name: &str, direction: Direction) -> DeclId {
        let schema = patch::patch(schema);
        let kind = self.struct_kind(object(&schema), name, direction, None);
        self.decls.push(Pending {
            direction,
            doc: string(&schema, "description"),
            kind,
            fixed: Some(name.to_owned()),
            candidates: Vec::new(),
        });
        self.decls.len() - 1
    }

    fn fix_name(&mut self, id: DeclId, name: &str) {
        self.decls[id].fixed = Some(name.to_owned());
    }

    /// The nested type of this structure, shared with every other place that has it.
    fn intern(
        &mut self,
        kind: Kind,
        direction: Direction,
        place: &str,
        doc: Option<String>,
    ) -> DeclId {
        // Literals are the same type on both sides.
        let direction = if matches!(kind, Kind::Enum(_)) {
            Direction::Shared
        } else {
            direction
        };
        let key = format!("{direction:?} {kind:?}");
        let id = *self.known.entry(key).or_insert_with(|| {
            self.decls.push(Pending {
                direction,
                doc,
                kind,
                fixed: None,
                candidates: Vec::new(),
            });
            self.decls.len() - 1
        });
        self.decls[id].candidates.push(place.to_owned());
        id
    }

    fn object(
        &mut self,
        schema: &Map<String, Value>,
        place: &str,
        direction: Direction,
        tag: Option<Tag>,
    ) -> DeclId {
        let doc = schema
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let kind = self.struct_kind(schema, place, direction, tag);
        self.intern(kind, direction, place, doc)
    }

    fn struct_kind(
        &mut self,
        schema: &Map<String, Value>,
        place: &str,
        direction: Direction,
        tag: Option<Tag>,
    ) -> Kind {
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let empty = Map::new();
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let mut fields = Vec::new();
        for (wire, field) in properties {
            let place = format!("{place}{}", pascal(wire));
            let is_implied = tag
                .as_ref()
                .is_some_and(|tag| tag.wire == *wire && tag.values.len() == 1);
            let (ty, nullable) = if is_implied {
                (Ty::Str, false)
            } else {
                self.ty(field, &place, direction)
            };
            fields.push(Field {
                wire: wire.clone(),
                ty,
                required: required.contains(&wire.as_str()),
                nullable,
                doc: string(field, "description"),
            });
        }
        Kind::Struct { fields, tag }
    }

    /// The type of `schema`, and whether it also takes `null`.
    fn ty(&mut self, schema: &Value, place: &str, direction: Direction) -> (Ty, bool) {
        let node = object(schema);
        if let Some(reference) = node.get("$ref").and_then(Value::as_str) {
            let name = reference.rsplit('/').next().expect("a name");
            return (Ty::Decl(self.definitions[name]), false);
        }
        if let Some(members) = node.get("anyOf").and_then(Value::as_array) {
            return self.union(members, place, direction);
        }
        let values = node.get("enum").and_then(Value::as_array);
        let ty = match node.get("type").and_then(Value::as_str) {
            Some("string") => match values {
                Some(values) => {
                    let values = strings(values);
                    Ty::Decl(self.intern(Kind::Enum(values), direction, place, None))
                }
                None => Ty::Str,
            },
            Some("boolean") => Ty::Bool,
            Some("integer") => Ty::Int,
            Some("number") => Ty::Number,
            Some("array") => {
                let (item, nullable) = self.ty(&node["items"], &format!("{place}Item"), direction);
                assert!(
                    !nullable,
                    "{place}: a list of nullable items is not supported"
                );
                Ty::List(Box::new(item))
            }
            Some("object") if node.contains_key("properties") => {
                Ty::Decl(self.object(node, place, direction, None))
            }
            Some("object") => match node.get("additionalProperties") {
                Some(value @ Value::Object(_)) => {
                    let (value, nullable) = self.ty(value, &format!("{place}Value"), direction);
                    assert!(
                        !nullable,
                        "{place}: a map to nullable values is not supported"
                    );
                    Ty::Map(Box::new(value))
                }
                _ => Ty::Map(Box::new(Ty::Any)),
            },
            None if node.keys().all(|key| key == "description") => Ty::Any,
            _ => panic!("{place}: unsupported schema {schema}"),
        };
        (ty, false)
    }

    fn union(&mut self, members: &[Value], place: &str, direction: Direction) -> (Ty, bool) {
        let mut rest: Vec<&Value> = Vec::new();
        let mut nullable = false;
        for member in members {
            if kind_of(member) == "null" {
                nullable = true;
            } else if !rest.contains(&member) {
                rest.push(member);
            }
        }
        if let [only] = rest[..] {
            let (ty, inner) = self.ty(only, place, direction);
            return (ty, nullable || inner);
        }
        let kinds: Vec<&str> = rest.iter().map(|member| kind_of(member)).collect();
        let ty = match kinds[..] {
            // Same type with other limits, or literals next to any string.
            ["integer", "integer"] => Ty::Int,
            ["string", "string"] => Ty::Str,
            // Effect encodes `Infinity`, `-Infinity` and `NaN` as strings.
            ["number", "string"] if rest[1].get("enum").is_some() => Ty::Number,
            ["string", "boolean"] => Ty::StrOrBool,
            ["integer", "string"] => Ty::IntOrStr,
            _ if kinds.iter().all(|kind| *kind == "object") => self.tagged(&rest, place, direction),
            ["string", ..] if kinds[1..].iter().all(|kind| *kind == "object") => {
                let mut variants = vec![("Text".to_owned(), Ty::Str)];
                for member in &rest[1..] {
                    let first = member["required"][0].as_str().expect("a required field");
                    let name = pascal(first);
                    let id =
                        self.object(object(member), &format!("{place}{name}"), direction, None);
                    variants.push((name, Ty::Decl(id)));
                }
                Ty::Decl(self.intern(Kind::Untagged(variants), direction, place, None))
            }
            _ => panic!("{place}: unsupported union of {kinds:?}"),
        };
        (ty, nullable)
    }

    fn tagged(&mut self, members: &[&Value], place: &str, direction: Direction) -> Ty {
        let literals = |member: &Value, field: &str| -> Option<Vec<String>> {
            Some(strings(
                member["properties"].get(field)?.get("enum")?.as_array()?,
            ))
        };
        let is_catch_all = |member: &Value| {
            let properties = member["properties"].as_object();
            properties.is_some_and(|fields| {
                fields.len() == 1
                    && fields
                        .values()
                        .all(|field| *field == json!({"type": "string"}))
            })
        };
        let (members, catch_all) = match members {
            [known @ .., last] if is_catch_all(last) => (known, true),
            _ => (members, false),
        };
        let tag = members[0]["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .find(|field| {
                members
                    .iter()
                    .all(|member| literals(member, field).is_some())
            })
            .unwrap_or_else(|| panic!("{place}: no literal field tells the variants apart"))
            .clone();
        let mut variants = Vec::new();
        for (index, member) in members.iter().enumerate() {
            let values = literals(member, &tag).expect("literals");
            let name = match &values[..] {
                [value] => pascal(value),
                values => names::variant(values)
                    .map_or_else(|| format!("Variant{}", index + 1), str::to_owned),
            };
            let tag = Tag {
                wire: tag.clone(),
                values,
            };
            let id = self.object(
                object(member),
                &format!("{place}{name}"),
                direction,
                Some(tag),
            );
            variants.push((name, id));
        }
        Ty::Decl(self.intern(
            Kind::Tagged {
                tag,
                variants,
                catch_all,
            },
            direction,
            place,
            None,
        ))
    }

    fn finish(self, server: (String, String), mut tools: Vec<Tool>) -> Model {
        // A nested type equal to a top-level one is that type.
        let top: HashMap<String, DeclId> = self
            .decls
            .iter()
            .enumerate()
            .filter(|(_, decl)| decl.fixed.is_some())
            .map(|(id, decl)| (format!("{:?} {:?}", decl.direction, decl.kind), id))
            .rev()
            .collect();
        let resolve: Vec<DeclId> = self
            .decls
            .iter()
            .enumerate()
            .map(|(id, decl)| match decl.fixed {
                Some(_) => id,
                None => *top
                    .get(&format!("{:?} {:?}", decl.direction, decl.kind))
                    .unwrap_or(&id),
            })
            .collect();
        let mut taken: Vec<String> = Vec::new();
        let mut decls = Vec::new();
        for pending in self.decls {
            let name = pending
                .fixed
                .clone()
                .unwrap_or_else(|| match &pending.kind {
                    Kind::Enum(values) => names::enumeration(values)
                        .map_or_else(|| shortest(&pending.candidates), str::to_owned),
                    _ => shortest(&pending.candidates),
                });
            decls.push(Decl {
                name,
                direction: pending.direction,
                doc: pending.doc,
                kind: rewrite(pending.kind, &resolve),
            });
        }
        let mut order = Vec::new();
        for tool in &mut tools {
            for id in [Some(tool.input), tool.output].into_iter().flatten() {
                visit(id, &decls, &mut order);
            }
        }
        for &id in &order {
            assert!(
                !taken.contains(&decls[id].name),
                "two types are named {}",
                decls[id].name
            );
            taken.push(decls[id].name.clone());
        }
        Model {
            server,
            decls,
            order,
            tools,
        }
    }
}

fn shortest(candidates: &[String]) -> String {
    candidates
        .iter()
        .min_by_key(|name| name.len())
        .expect("a place")
        .clone()
}

fn rewrite_ty(ty: Ty, resolve: &[DeclId]) -> Ty {
    match ty {
        Ty::Decl(id) => Ty::Decl(resolve[id]),
        Ty::List(item) => Ty::List(Box::new(rewrite_ty(*item, resolve))),
        Ty::Map(value) => Ty::Map(Box::new(rewrite_ty(*value, resolve))),
        other => other,
    }
}

fn rewrite(kind: Kind, resolve: &[DeclId]) -> Kind {
    match kind {
        Kind::Struct { fields, tag } => Kind::Struct {
            fields: fields
                .into_iter()
                .map(|field| Field {
                    ty: rewrite_ty(field.ty, resolve),
                    ..field
                })
                .collect(),
            tag,
        },
        Kind::Tagged {
            tag,
            variants,
            catch_all,
        } => Kind::Tagged {
            tag,
            catch_all,
            variants: variants
                .into_iter()
                .map(|(name, id)| (name, resolve[id]))
                .collect(),
        },
        Kind::Untagged(variants) => Kind::Untagged(
            variants
                .into_iter()
                .map(|(name, ty)| (name, rewrite_ty(ty, resolve)))
                .collect(),
        ),
        other @ Kind::Enum(_) => other,
    }
}

fn visit(id: DeclId, decls: &[Decl], order: &mut Vec<DeclId>) {
    fn visit_ty(ty: &Ty, decls: &[Decl], order: &mut Vec<DeclId>) {
        match ty {
            Ty::Decl(id) => visit(*id, decls, order),
            Ty::List(inner) | Ty::Map(inner) => visit_ty(inner, decls, order),
            _ => {}
        }
    }
    if order.contains(&id) {
        return;
    }
    match &decls[id].kind {
        Kind::Struct { fields, .. } => {
            for field in fields {
                visit_ty(&field.ty, decls, order);
            }
        }
        Kind::Tagged { variants, .. } => {
            for (_, id) in variants {
                visit(*id, decls, order);
            }
        }
        Kind::Untagged(variants) => {
            for (_, ty) in variants {
                visit_ty(ty, decls, order);
            }
        }
        Kind::Enum(_) => {}
    }
    order.push(id);
}

fn object(value: &Value) -> &Map<String, Value> {
    value
        .as_object()
        .unwrap_or_else(|| panic!("expected a schema object, got {value}"))
}

fn kind_of(schema: &Value) -> &str {
    schema.get("type").and_then(Value::as_str).unwrap_or("any")
}

fn string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn strings(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}
