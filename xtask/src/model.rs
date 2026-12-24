//! Reads the AES70-2 class model from Enterprise Architect's XMI.
//!
//! The UML section names each operation's parameters and gives their directions; the
//! vendor extension holds everything else. The two are joined by `xmi:id`.

use roxmltree::{Document, Node};
use std::collections::{BTreeMap, HashMap, HashSet};

const XMI: &str = "http://schema.omg.org/spec/XMI/2.1";

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElementId {
    pub level: u16,
    pub index: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
    InOut,
}

#[derive(Debug, Clone)]
pub struct Parameter {
    pub name: String,
    pub ty: String,
    pub direction: Direction,
}

#[derive(Debug, Clone)]
pub struct Property {
    pub id: ElementId,
    pub name: String,
    pub ty: String,
    pub is_static: bool,
    pub deprecated: bool,
    /// What it is until it is set, as Rust, if that is not its type's default.
    pub initial: Option<String>,
}

/// A method or an event.
#[derive(Debug, Clone)]
pub struct Operation {
    pub id: ElementId,
    pub name: String,
    pub parameters: Vec<Parameter>,
    pub deprecated: bool,
}

#[derive(Debug, Clone)]
pub struct Class {
    pub id: Vec<u16>,
    pub version: u16,
    pub name: String,
    pub properties: Vec<Property>,
    pub methods: Vec<Operation>,
    pub events: Vec<Operation>,
    pub deprecated: bool,
}

#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    pub ty: String,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub name: String,
    pub value: i64,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Primitive,
    Typedef(String),
    Bitset { base: String, items: Vec<Item> },
    Enum { wide: bool, items: Vec<Item> },
    Struct(Vec<Field>),
}

#[derive(Debug, Clone)]
pub struct Datatype {
    pub name: String,
    pub kind: Kind,
    pub deprecated: bool,
}

#[derive(Debug)]
pub struct Model {
    /// In class ID order, so that a parent precedes its children.
    pub classes: Vec<Class>,
    pub datatypes: BTreeMap<String, Datatype>,
}

fn is(node: &Node, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| is(n, name))
}

/// The `item` elements of `node`'s `list` child.
fn listed<'a, 'i>(
    node: Node<'a, 'i>,
    list: &str,
    item: &'static str,
) -> impl Iterator<Item = Node<'a, 'i>> {
    child(node, list)
        .into_iter()
        .flat_map(move |l| l.children().filter(move |n| is(n, item)))
}

fn child_attribute<'a>(node: Node<'a, '_>, name: &str, attribute: &str) -> Option<&'a str> {
    child(node, name)?.attribute(attribute)
}

fn is_deprecated(node: Node) -> bool {
    child_attribute(node, "stereotype", "stereotype") == Some("deprecated")
}

/// An element's ID from its style: `04m02` is method 4.2. Other codes may follow it.
fn element_id(node: Node) -> Option<(char, ElementId)> {
    let style = child_attribute(node, "style", "value")?
        .split_whitespace()
        .next()?;
    let letter = style.chars().find(|c| c.is_ascii_alphabetic())?;
    let (level, index) = style.split_once(letter)?;
    Some((
        letter,
        ElementId {
            level: level.parse().ok()?,
            index: index.parse().ok()?,
        },
    ))
}

fn element_type(node: Node) -> String {
    child_attribute(node, "properties", "type")
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn element_name(node: Node) -> Option<String> {
    Some(node.attribute("name")?.trim().to_owned())
}

/// Drops a deprecated element whose ID a live one has taken over.
fn drop_replaced<T, K: std::hash::Hash + Eq>(
    elements: &mut Vec<T>,
    id: impl Fn(&T) -> K,
    deprecated: impl Fn(&T) -> bool,
) {
    let live: HashSet<K> = elements
        .iter()
        .filter(|e| !deprecated(e))
        .map(&id)
        .collect();
    elements.retain(|e| !deprecated(e) || !live.contains(&id(e)));
}

type Declared = HashMap<String, Vec<(String, String, Direction)>>;

fn declared_parameters(root: Node) -> Declared {
    let mut declared = Declared::new();
    for operation in root.descendants().filter(|n| is(n, "ownedOperation")) {
        let Some(id) = operation.attribute((XMI, "id")) else {
            continue;
        };
        let parameters = operation
            .children()
            .filter(|n| is(n, "ownedParameter"))
            .filter_map(|p| {
                let direction = match p.attribute("direction")? {
                    "in" => Direction::In,
                    "out" => Direction::Out,
                    "inout" => Direction::InOut,
                    _ => return None,
                };
                Some((
                    p.attribute((XMI, "id"))?.to_owned(),
                    element_name(p)?,
                    direction,
                ))
            })
            .collect();
        declared.insert(id.to_owned(), parameters);
    }
    declared
}

fn deprecated_ids<'a>(root: Node<'a, '_>) -> HashSet<&'a str> {
    root.descendants()
        .filter(|n| is(n, "packagedElement") && n.attribute((XMI, "type")) == Some("uml:Package"))
        .filter(|n| {
            n.attribute("name")
                .is_some_and(|n| n.starts_with("Deprecated"))
        })
        .flat_map(|p| p.descendants().filter_map(|n| n.attribute((XMI, "id"))))
        .collect()
}

fn read_class(element: Node, name: String, deprecated: bool, declared: &Declared) -> Option<Class> {
    let attributes: Vec<_> = listed(element, "attributes", "attribute").collect();
    let initial = |wanted: &str| {
        attributes
            .iter()
            .find(|a| a.attribute("name") == Some(wanted))
            .and_then(|a| child_attribute(*a, "initial", "body"))
    };
    let id: Vec<u16> = initial("ClassID")?
        .trim()
        .split('.')
        .map(|f| f.parse().ok())
        .collect::<Option<_>>()?;
    let level = id.len() as u16;

    let mut properties: Vec<Property> = attributes
        .iter()
        .filter_map(|a| match element_id(*a)? {
            ('p', id) if id.level == level => Some(Property {
                id,
                name: element_name(*a)?,
                ty: element_type(*a),
                is_static: child_attribute(*a, "properties", "static") == Some("1"),
                initial: None,
                deprecated: is_deprecated(*a),
            }),
            _ => None,
        })
        .collect();
    drop_replaced(&mut properties, |p| p.id, |p| p.deprecated);
    properties.sort_by_key(|p| p.id);

    let (mut methods, mut events) = (Vec::new(), Vec::new());
    for operation in listed(element, "operations", "operation") {
        let Some((letter, id)) = element_id(operation) else {
            continue;
        };
        let (Some(name), Some(idref)) =
            (element_name(operation), operation.attribute((XMI, "idref")))
        else {
            continue;
        };
        if id.level != level {
            continue;
        }
        let types: HashMap<_, _> = listed(operation, "parameters", "parameter")
            .filter_map(|p| Some((p.attribute((XMI, "idref"))?, element_type(p))))
            .collect();
        let parameters = declared
            .get(idref)
            .into_iter()
            .flatten()
            .map(|(id, name, direction)| Parameter {
                name: name.clone(),
                ty: types.get(id.as_str()).cloned().unwrap_or_default(),
                direction: *direction,
            });
        let operation = Operation {
            id,
            name,
            parameters: parameters.collect(),
            deprecated: is_deprecated(operation),
        };
        match letter {
            'm' => methods.push(operation),
            'e' => events.push(operation),
            _ => {}
        }
    }
    for operations in [&mut methods, &mut events] {
        drop_replaced(operations, |o| o.id, |o| o.deprecated);
        operations.sort_by_key(|o| o.id);
    }
    let version = initial("ClassVersion")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(1);
    Some(Class {
        id,
        version,
        name,
        properties,
        methods,
        events,
        deprecated,
    })
}

/// EA writes only the first of several stereotypes as the property, so a deprecated
/// datatype's kind is the next one in its cross-references.
fn stereotype<'a>(element: Node<'a, '_>) -> &'a str {
    let first = child_attribute(element, "properties", "stereotype").unwrap_or_default();
    if first != "deprecated" {
        return first;
    }
    child_attribute(element, "xrefs", "value")
        .into_iter()
        .flat_map(|x| x.split("@STEREO;Name=").skip(1))
        .filter_map(|x| x.split(';').next())
        .find(|x| *x != "deprecated")
        .unwrap_or(first)
}

fn read_items(element: Node) -> Vec<Item> {
    let mut items: Vec<_> = listed(element, "attributes", "attribute")
        .filter_map(|a| {
            let body = child_attribute(a, "initial", "body")?.trim();
            let value = match body.strip_prefix("0x") {
                Some(hex) => i64::from_str_radix(hex, 16).ok()?,
                None => body.parse().ok()?,
            };
            Some((
                Item {
                    name: element_name(a)?,
                    value,
                },
                is_deprecated(a),
            ))
        })
        .collect();
    drop_replaced(&mut items, |i| i.0.value, |i| i.1);
    items.into_iter().map(|i| i.0).collect()
}

fn read_datatype(
    element: Node,
    name: String,
    deprecated: bool,
    names: &HashMap<&str, &str>,
) -> Option<Datatype> {
    let base = listed(element, "links", "Generalization")
        .find(|g| g.attribute("start") == element.attribute((XMI, "idref")))
        .and_then(|g| names.get(g.attribute("end")?))
        .map(|n| n.to_string());
    let kind = match stereotype(element) {
        "primitive" => Kind::Primitive,
        "typedef" => Kind::Typedef(base.unwrap_or_default()),
        "bitset" => Kind::Bitset {
            base: base.unwrap_or_else(|| "OcaUint16".into()),
            items: read_items(element),
        },
        s @ ("enum" | "enumlong") => Kind::Enum {
            wide: s == "enumlong",
            items: read_items(element),
        },
        "struct" => Kind::Struct(
            // a deprecated field still has its place in the encoding
            listed(element, "attributes", "attribute")
                .filter_map(|a| {
                    Some(Field {
                        name: element_name(a)?,
                        ty: element_type(a),
                    })
                })
                .collect(),
        ),
        _ => return None,
    };
    Some(Datatype {
        name,
        kind,
        deprecated,
    })
}

impl Model {
    pub fn read(bytes: &[u8]) -> Result<Self> {
        // roxmltree takes UTF-8 only; EA writes windows-1252, and says so
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(100)]).to_lowercase();
        let encoding = if head.contains("windows-1252") {
            encoding_rs::WINDOWS_1252
        } else {
            encoding_rs::UTF_8
        };
        let text = encoding.decode(bytes).0;
        let document = Document::parse(&text)?;
        let root = document.root_element();

        let declared = declared_parameters(root);
        let deprecated = deprecated_ids(root);
        let elements: Vec<_> = root
            .children()
            .filter(|n| is(n, "Extension"))
            .flat_map(|e| e.descendants().filter(|n| is(n, "element")))
            .collect();
        let names: HashMap<_, _> = elements
            .iter()
            .filter_map(|e| Some((e.attribute((XMI, "idref"))?, e.attribute("name")?)))
            .collect();

        let mut classes = Vec::new();
        let mut datatypes = BTreeMap::new();
        for element in elements {
            let Some(name) = element_name(element) else {
                continue;
            };
            let deprecated = element
                .attribute((XMI, "idref"))
                .is_some_and(|id| deprecated.contains(id))
                || child_attribute(element, "properties", "stereotype") == Some("deprecated");
            if let Some(class) = read_class(element, name.clone(), deprecated, &declared) {
                classes.push(class);
            } else if let Some(datatype) = read_datatype(element, name.clone(), deprecated, &names)
            {
                // a live datatype wins over a deprecated one of the same name
                if !deprecated || !datatypes.contains_key(&name) {
                    datatypes.insert(name, datatype);
                }
            }
        }
        if classes.is_empty() {
            return Err(
                "no control classes found: is this an Enterprise Architect XMI export?".into(),
            );
        }
        classes.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self { classes, datatypes })
    }
}
